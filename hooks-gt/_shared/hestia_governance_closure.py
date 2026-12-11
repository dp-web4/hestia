#!/usr/bin/env python3
# hestia-gt-sha256: 8151a52f5ebe7c85ed09c6ca519ee47886dc40973d5e03062b80e46d11d30e51  (published ground truth; manifest: hooks-gt)
"""hestia_governance_closure — ONE governance-access classifier for every harness shim.

PRD gate-consolidation §5 / §6.B / §7.3(8): the effective governance CLOSURE — the files that
decide policy, the shared modules they import, the installers that put them in force, and the
registration configs that select which shim runs — must be protected from writes BY ANY MEMBER,
uniformly, from every adopting harness. Today each gate carries its own hand-copy of that
predicate (claude-code: _SELF_MARKERS/_GOVERNANCE_FILES/_touches_self; kimi: Gate 1c, restored
as a raw text-match; codex: nothing at all). This module is the single replacement.

GOVERNANCE-ACCESS, NOT SELF-ACCESS (dp, ratified — PR #370 line)
----------------------------------------------------------------
The check is ACCESSOR-AGNOSTIC. "Self" is the wrong key: self-access is delegable (member A
asks member B to edit A's gate, and B's "it isn't MY gate" makes the write ordinary). What is
protected is the UNION of all registered plugins' governance closures, against a write from
ANY member. Member A editing member B's gate is exactly the attack this catches.

KEYED ON WRITE POSITION, NEVER TEXT MENTION (dp, ratified)
----------------------------------------------------------
A tool call is a governance write only if a WRITE-POSITION argument resolves into the closure:
  * Write/Edit/NotebookEdit (and unknown tools, conservatively): file_path / path /
    notebook_path.
  * Bash: parsed write positions only — redirect targets (>, >>, &>, >|), tee arguments,
    cp/install/rsync DESTINATION (mv: EVERY operand — the source is destroyed too), sed -i
    file args, chmod/chown/chgrp/truncate/ln -sf targets, rm/unlink/rmdir/shred targets,
    dd of=, touch targets, git checkout -- / git restore / git clean / git rm / git mv
    pathspecs (git rm/mv --dry-run/-n writes nothing).
A command that merely NAMES a closure file in a read position (grep pattern, find -name, cat
source, cp SOURCE, ls) is classified "read" — allowed, witnessed by the caller. Payload text
(Write `content`, Edit `old_string`/`new_string`, heredoc bodies) is NEVER a haystack: a
document ABOUT the gate is not a write TO the gate. This kills the three measured
false-positive classes (a read-only find denied; a chained benign rm denied; an Edit denied
where the same Write passed) — each is a named regression test in the test file.

MATCHING IS SEGMENT-BASED, RESOLVE-FIRST. Candidates are matched raw AND cwd-joined AND
realpath'd (symlink aliases and `..` resolve before any segment is consulted), then compared
as whole path segments — never substrings — so `plugins/kimi/hooks-backup` does not match
`plugins/*/hooks` (the substring-boundary bug class the core documents as fixed).

Read matching is deliberately BROADER than write matching: a common hook filename
(pre_tool_use.py etc.) counts as a write target only under a hooks/ segment (a stray
witness.py in a vendor tree is not the gate — denying it would be a fresh FP), but a bare
mention of it anywhere classifies as "read" so reconnaissance stays visible as a witnessed
pattern. Over-witnessing a read costs nothing; over-denying a write manufactures bypasses.

CRITERIA LIVE IN THE VAULT; THE FLOOR LIVES HERE (fail-safe literal)
--------------------------------------------------------------------
The closure registry is the union of per-plugin closure manifests (each plugin's expects.json
may declare a `closure` key: dirs / files / hooks_only_files / paths). A new plugin extends
the union by declaring its own closure in its own manifest — no core edit, no peer edit (this
kills the cross-plugin coupling where adding a plugin meant editing other plugins' marker
tuples). If the registry is unreadable the module falls back to LITERAL_FLOOR, a hardcoded
minimal closure — fail-SAFE: the registry can only TIGHTEN the floor (union semantics), never
loosen it. An unreadable vault yields the floor, never an empty (open) closure. This is the
same reasoning as the core's "mirrored, not imported" note: a load failure must not disarm
the check.

EACH MEMBER'S INSTALLED SURFACE IS DERIVED FROM ITS INSTALL DECLARATION
-----------------------------------------------------------------------
A member's gate runs from where the installer put it, under the entry name its harness
invokes, wired in by a harness config file — expects.json `install.dest`,
`install.gate_probe.entry` and `install.registration.path`. Those three declarations ARE the
member's governance surface on a running seat, so the closure derives it from them
(_closure_from_install) instead of hoping each member's names match a basename list written
before it existed: the dest dir becomes a dir marker, the entry basename a hooks-dir name,
the registration path an exact path. A list keyed on names is a list of the members its
author knew; a member with a different entry name or harness home falls outside it silently.

The installed module has no manifests beside it ($HESTIA_HOME/shared holds the engine only),
so its registry is empty and only the floor holds there. The floor therefore carries a
SNAPSHOT of every member's install declaration (MEMBER_INSTALL_DECLARATIONS), derived by the
same function, and a drift test pins that snapshot equal to the manifests — a member whose
gate moves or is renamed without the snapshot following is red in CI, not open on a seat.
Literal names stay in LITERAL_FLOOR too, as the backstop under both.

FAIL-CLOSED CONTRACT — WITH A DELIBERATE, LOAD-BEARING ASYMMETRY
----------------------------------------------------------------
classify() NEVER raises to the caller and this module never calls sys.exit (it returns a
ClosureVerdict; a shim cannot mistake "the classifier crashed" for "allowed"). But the two
phases fail in OPPOSITE directions, on purpose:

  * An internal error while determining WRITE positions fails CLOSED: classification "write",
    rule "governance-closure-internal-error". A crash on the write path must not let a
    governance write through.
  * An internal error while scanning READ mentions fails OPEN-as-read: classification "read"
    (rule "governance-closure-read-internal-error", for diagnostics). Reads cannot mutate the
    closure, and a read that fails closed would recreate the exact false-positive → bypass →
    friction loop this module exists to end. The write phase has ALREADY returned by the time
    the read phase runs, so nothing write-shaped can hide behind this.

An UNPARSEABLE Bash command (tokenizer failure, e.g. unbalanced quotes) is a narrower case:
write positions are undecidable, so if any raw token matches the closure the command is
classified "write" with rule "governance-closure-unparseable-command" (fail-closed on
ambiguity), and "none" when nothing in it touches the closure vocabulary.

This module is LAW-adjacent classification, not mechanism: transport-free (no sockets, no
daemon), no sys.exit, stdlib only. Witnessing the read, escalating the write, and rendering
the refusal stay in the caller (the shim / hestia_gate_mechanism).

DISCLOSED LIMITS (each is a daemon-preset-backed residual, not a silent hole):
  * Indirection (`bash helper.sh` where helper.sh writes the gate) is not chased — the write
    happens in a child process this classifier never sees; the daemon's destructive preset
    and the witness chain remain behind it. Chasing command text was the FP factory.
  * Wrapper stripping (sudo/env/timeout/...) is best-effort; a confusingly wrapped write may
    classify as none. Same residual backstop.
  * `ln` with a single operand (link lands in cwd) is not resolved.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shlex
from dataclasses import dataclass
from typing import Any, Callable, Iterable, Optional

__all__ = [
    "ClosureVerdict",
    "Closure",
    "LITERAL_FLOOR",
    "FAILSAFE_CLOSURE",
    "MEMBER_INSTALL_DECLARATIONS",
    "RULE_WRITE",
    "RULE_WRITE_UNPARSEABLE",
    "RULE_OUT_OF_GRAMMAR",
    "RULE_OPAQUE_WRITER",
    "RULE_INTERNAL",
    "RULE_READ_INTERNAL",
    "classify",
    "write_verdicts",
    "load_closure",
    "default_closure",
    "attest_shims",
    "resolve_location",
    "declared_dest",
    "registered_closure",
]

# ── Rule ids (returned to the shim; the shim's refusal/witness names the RULE and the ACT) ──
RULE_WRITE = "governance-closure-write"
RULE_WRITE_UNPARSEABLE = "governance-closure-unparseable-command"
# REPAIR 2 (GPT fleet-review blocker 1): a Bash command OUTSIDE the supported shell grammar —
# a substitution/variable in a write position, a shell block/conditional, `bash -c`/`sh -c`/
# `eval`, or a `git apply`/`patch` invocation — whose write set the classifier therefore
# CANNOT resolve. Fail-closed as a write ONLY when closure vocabulary appears anywhere in the
# command (a benign out-of-grammar command that names nothing closure-ish must stay "none",
# or we recreate the friction→bypass loop). See the SUPPORTED GRAMMAR block below.
RULE_OUT_OF_GRAMMAR = "governance-closure-out-of-grammar"
# An opaque patch writer (patch / git apply / git am) whose patch CONTENT could not be
# read: the write set is unknowable, so the act is refused UNCONDITIONALLY — no
# vocabulary condition (GPT second pass: a patch file named /tmp/x.patch carries no
# closure vocabulary on the argv while its content writes the closure). When the patch
# IS readable, its +++/---/rename targets are extracted and classified precisely.
RULE_OPAQUE_WRITER = "governance-closure-opaque-writer"
RULE_INTERNAL = "governance-closure-internal-error"
RULE_READ_INTERNAL = "governance-closure-read-internal-error"


@dataclass(frozen=True)
class ClosureVerdict:
    """What the shim acts on. classification is the ONLY control field:

    "none"  -> not a governance-closure act; proceed to ordinary gates.
    "read"  -> touches/mentions the closure in a non-write position; ALLOWED — the shim
               emits its gate_self_read witness and proceeds.
    "write" -> a write-position argument resolves into the closure; the shim refuses,
               witnesses gate_self_access, and runs its escalation/claim flow.
    `marker` is the matched closure element (the REASON); `resource` is the concrete
    argument that matched (the ACT — a human's basis for approving an escalation).
    `source` says which closure decided: "registry+floor" or "floor".
    `resolved` are the other spellings of `resource` the match consulted — cwd-joined and
    realpath'd, only where they differ — so an alias that matched by its destination carries
    that destination to the escalation's price, not only the alias (Codex review of #1239).
    `landing` is the one LOCATION the access reaches (#1247): home-expanded, joined onto the
    effective cwd, and realpath'd (`resolve_location`). Writes use it for daemon pricing; reads
    use it for target evidence (#487). It is separate from `resolved`, because the two answer
    different questions: `resolved` lists every spelling the match consulted; `landing` names
    where the access lands.
    """
    classification: str            # "none" | "read" | "write"
    rule: Optional[str] = None     # rule id on "write" (and diagnostics on read-internal)
    marker: Optional[str] = None   # matched closure element
    resource: Optional[str] = None  # the argument that resolved into the closure
    source: str = "floor"
    resolved: tuple = ()
    # The LOCATION the write reaches, as this classifier resolved it: home-expanded, joined
    # onto the caller's cwd when relative, realpath'd (symlinks and `..` resolved). `resource`
    # is the argument as written (it can be relative, or a name inside a `cd`); this is where it
    # lands. Set on a resolved read or write. For writes it is what the daemon prices a member's
    # gate entry from, by location, so the price never depends on how the act was spelled or summarised.
    # (#1247 named this `resolved`; re-stacked on #1239, whose cleared `resolved` is the tuple
    # above, it is `landing`.)
    landing: Optional[str] = None


# ── The closure — segment-pattern matchers, tighten-only union ──────────────────────────────
def resolve_location(target: str, cwd: Optional[str] = None) -> Optional[str]:
    """Where `target` lands: home-expanded, cwd-joined when relative, then realpath'd. A
    relative target with no cwd to pin it is normalised but stays relative (realpath would
    resolve it against THIS process's cwd, which is not the classified command's)."""
    if not isinstance(target, str) or not target:
        return None
    try:
        p = os.path.expanduser(target.replace("\\", "/"))
        if not os.path.isabs(p):
            if not (isinstance(cwd, str) and cwd):
                return os.path.normpath(p)
            p = os.path.join(os.path.expanduser(cwd), p)
        return os.path.realpath(p)
    except (OSError, ValueError):
        return None


def _segments(path: str) -> tuple:
    p = path.replace("\\", "/").rstrip("/")
    return tuple(s for s in p.split("/") if s not in ("", "."))


def _seg_patterns(items: Iterable[str]) -> tuple:
    out = []
    for it in items:
        if isinstance(it, str):
            segs = _segments(it)
            if segs:
                out.append(segs)
    return tuple(out)


def _contains_run(segs: tuple, pat: tuple) -> bool:
    """True if `pat` appears as a CONSECUTIVE run of whole segments in `segs`.
    "*" matches exactly one segment. Whole-segment equality — never substring — so
    `.../hooks-backup/...` does not satisfy a `hooks` segment."""
    n = len(pat)
    if n == 0 or n > len(segs):
        return False
    for i in range(len(segs) - n + 1):
        if all(p == "*" or p == segs[i + j] for j, p in enumerate(pat)):
            return True
    return False


@dataclass(frozen=True)
class Closure:
    """A set of matchers. Immutable; grown only by union() — tighten-only by construction."""
    dir_markers: tuple = ()        # segment patterns; target in/under the dir is a write
    files_anywhere: tuple = ()     # distinctive basenames — govern wherever they live
    files_hooks_only: tuple = ()   # common basenames — write-match only under a hooks/ segment
    exact_paths: tuple = ()        # segment-suffix patterns (registration configs, installer)
    source: str = "floor"

    def union(self, other: "Closure", source: Optional[str] = None) -> "Closure":
        def u(a, b):
            return a + tuple(x for x in b if x not in a)
        return Closure(
            dir_markers=u(self.dir_markers, other.dir_markers),
            files_anywhere=u(self.files_anywhere, other.files_anywhere),
            files_hooks_only=u(self.files_hooks_only, other.files_hooks_only),
            exact_paths=u(self.exact_paths, other.exact_paths),
            source=source or self.source,
        )

    def _match_segments(self, segs: tuple, position: str) -> Optional[str]:
        if not segs:
            return None
        for pat in self.dir_markers:
            if _contains_run(segs, pat):
                return "/".join(pat)
        for pat in self.exact_paths:
            if len(pat) <= len(segs) and segs[-len(pat):] == pat:
                return "/".join(pat)
        base = segs[-1]
        if base in self.files_anywhere:
            return base
        if base in self.files_hooks_only:
            # WRITE needs the hooks/ context (a stray witness.py elsewhere is not the gate);
            # READ matches the bare name so reconnaissance is still witnessed.
            if position == "read" or "hooks" in segs:
                return base
        return None

    def forms(self, target: str, *, cwd: Optional[str] = None) -> list:
        """Every spelling `match` consults, raw first: raw, cwd-joined (when relative), and
        realpath'd forms — resolved BEFORE segment comparison (symlink/.. aliasing)."""
        if not isinstance(target, str) or not target:
            return []
        cands = [target]
        norm = target.replace("\\", "/")
        rel = not os.path.isabs(norm) and not norm.startswith("~")
        if cwd and isinstance(cwd, str) and rel:
            cands.append(os.path.join(cwd, norm))
        for c in list(cands):
            # realpath ONLY forms whose base is already pinned (absolute, ~, or joined onto the
            # caller's cwd). realpath on a bare relative resolves against the PROCESS cwd —
            # which is the classifying process's location, not the classified command's, and
            # made classification depend on where the gate happened to run (measured: the test
            # suite flipped verdicts based on the runner's cwd).
            if rel and c is target:
                continue
            try:
                rp = os.path.realpath(os.path.expanduser(c))
                if rp not in cands:
                    cands.append(rp)
            except (OSError, ValueError):
                pass
        return cands

    def match(self, target: str, *, cwd: Optional[str] = None,
              position: str = "write") -> Optional[str]:
        """The matched closure element, or None, over every form in `forms`."""
        for c in self.forms(target, cwd=cwd):
            hit = self._match_segments(_segments(c), position)
            if hit:
                return hit
        return None


# ── LITERAL_FLOOR — the fail-safe minimal closure, hardcoded HERE on purpose ────────────────
# If the registry/vault cannot be read, THIS is what still holds. The registry may only ADD.
# Mirrors (and must stay a superset in spirit of) hestia_gate_core.GOVERNANCE_FILES — kept as
# a literal, not an import, for the same reason the core documents: a failed import must not
# disarm the check on fail-open engines.
LITERAL_FLOOR = Closure(
    dir_markers=(
        ("plugins", "*", "hooks"),   # every registered plugin's hooks dir, accessor-agnostic
        ("plugins", "_shared"),      # the shared governance dir ITSELF: a NEW file dropped
                                     # beside the core is a closure write (measured 2026-08-13:
                                     # the pre-consolidation gate allowed exactly that, because
                                     # it protected known filenames, not the directory)
        ("hestia", "hooks"),
        # The member mesh's FIRE FLAGS ($HESTIA_HOME/mesh-fire.d/<member>, #1373/#1374): a flag there turns a
        # print-only watcher into one that launches a headless CLI for that member. install-watchers.sh checks
        # owner/mode/symlinks, but every governed member runs as the operator's UID, so only the gate can tell
        # the operator's flag from a member's. Creating, changing or removing anything in/under it is a closure
        # write (Nova's release gate on #1374: "a file's mere presence should not convey operator authority").
        ("mesh-fire.d",),
    ),
    files_anywhere=(
        "hestia_gate_core.py",
        "hestia_gate_mechanism.py",
        "hestia_governance_closure.py",   # this module is itself closure
        "gate_self_protection_test.py",
        # THE common gate (one-gate stage C): every seat's shim delegates its whole decision
        # to it. Governed wherever it lives, so the INSTALLED copy ($HESTIA_HOME/shared) is
        # closure too, not only the repo copy under plugins/_shared.
        "hestia_single_gate.py",
        # web4-hub DEPLOY closure (#415 / web4 #709, R7c limb): these decide WHICH hub
        # binary executes — a write redirecting which binary runs is equivalent to a
        # write to it, and that binary enforces its society's law. Distinctive names,
        # governed wherever they live.
        "web4-hub.service",
        "ratified-build.json",
        "ratify-build.sh",
    ),
    files_hooks_only=(
        "pre_tool_use.py",
        "society_pre_tool_use.py",
        "post_tool_use.py",
        "witness.py",
        "law_inject.py",
        # A harness whose gate entry is not named like the others. Also derived from that
        # member's install declaration (below); listed here as the literal backstop.
        "before_tool.py",
    ),
    exact_paths=(
        # The hub's STAGED EXECUTABLE (#415): deliberately a segment path, not a
        # basename — bare "hub" would match a third of the workspace.
        ("hub", "target", "release", "hub"),
        ("deploy", "install-members.sh"),
        (".claude", "settings.json"),
        (".claude", "settings.local.json"),
        (".codex", "config.toml"),
        (".kimi-code", "config.toml"),
        (".kimi", "config.toml"),
        (".gemini", "settings.json"),
        # Antigravity's global hook registration (#1746): beside gemini's, in the same tree.
        (".gemini", "config", "hooks.json"),
    ),
    source="floor",
)


# ── Install-declared surfaces — derived, so a member cannot fall outside by naming ──────────
def _home_relative(path: str) -> tuple:
    """Segments of an install path with its home anchor removed: `~/.x/hooks` -> (.x, hooks).
    The closure matches by segment run / suffix, so the home it lands in does not matter."""
    segs = _segments(path)
    if segs and segs[0] in ("~", "$HOME", "${HOME}"):
        segs = segs[1:]
    return segs


def _install_declaration(install: Any) -> Optional[dict]:
    """The governance-relevant part of one expects.json `install` block, normalised:
    {"member": str, "dest": str, "entry": str, "registration": [segments]}. None when unusable."""
    if not isinstance(install, dict):
        return None
    member = install.get("member")
    dest = install.get("dest")
    probe = install.get("gate_probe")
    entry = probe.get("entry") if isinstance(probe, dict) else None
    reg = install.get("registration")
    reg_path = reg.get("path") if isinstance(reg, dict) else None
    out: dict = {}
    if isinstance(member, str) and member:
        out["member"] = member
    if isinstance(dest, str) and dest:
        out["dest"] = dest
    if isinstance(entry, str) and entry:
        out["entry"] = entry
    if isinstance(reg_path, list) and reg_path and all(isinstance(s, str) for s in reg_path):
        out["registration"] = list(reg_path)
    return out or None


def _closure_from_install(install: Any) -> Optional[Closure]:
    """One member's installed governance surface, from its expects.json `install` block."""
    return _closure_from_declaration(_install_declaration(install))


def _closure_from_declaration(decl: Optional[dict]) -> Optional[Closure]:
    """Derive one member's installed governance surface from its normalised declaration.

    * dest  -> dir marker: every file the installer puts there (gate entry, witness, helpers,
               and a NEW file dropped beside them) is a closure write.
    * entry -> hooks-dir name: the entry basename governs under any hooks/ segment, as the
               conventionally named entries already do (repo copies, published copies).
    * registration -> exact path: the harness config that selects which gate runs.
    A dest or registration of fewer than two segments is IGNORED, not widened: `hooks` or
    `settings.json` alone would govern every same-named dir or file anywhere."""
    if not isinstance(decl, dict):
        return None
    dirs, hooks_only, paths = [], [], []
    dest = decl.get("dest")
    if isinstance(dest, str):
        segs = _home_relative(dest)
        if len(segs) >= 2:
            dirs.append(segs)
    entry = decl.get("entry")
    if isinstance(entry, str) and _segments(entry):
        hooks_only.append(_segments(entry)[-1])
    reg = decl.get("registration")
    if isinstance(reg, (list, tuple)):
        segs = tuple(s for s in reg if isinstance(s, str) and s not in ("", ".", "~"))
        if len(segs) >= 2:
            paths.append(segs)
    if not (dirs or hooks_only or paths):
        return None
    return Closure(dir_markers=tuple(dirs), files_hooks_only=tuple(hooks_only),
                   exact_paths=tuple(paths), source="install")


# Snapshot of every member's install declaration, for the INSTALLED module (which has no
# manifests beside it). Generated from plugins/*/expects.json by _install_declaration and
# pinned equal to them by member_install_surface_test.py — edit the manifest, then this.
MEMBER_INSTALL_DECLARATIONS = {
    "antigravity": {"member": "antigravity", "dest": "~/.gemini/hestia-plugins/antigravity/hooks",
                    "entry": "hooks/pre_tool_use.py",
                    "registration": [".gemini", "config", "hooks.json"]},
    "claude-code": {"member": "claude-code", "dest": "~/.claude/hooks/hestia",
                    "entry": "hooks/pre_tool_use.py", "registration": [".claude", "settings.json"]},
    "codex": {"member": "codex", "dest": "~/.codex/hooks", "entry": "hooks/pre_tool_use.py",
              "registration": [".codex", "config.toml"]},
    "gemini": {"member": "gemini", "dest": "~/.gemini/hestia-plugins/gemini/hooks",
               "entry": "hooks/before_tool.py", "registration": [".gemini", "settings.json"]},
    "kimi": {"member": "kimi-code", "dest": "~/.kimi-code/hooks", "entry": "hooks/pre_tool_use.py",
             "registration": [".kimi-code", "config.toml"]},
}


def declared_dest(member_id: str, home: Optional[str]) -> Optional[str]:
    """Where this member's install declaration puts its hooks, home-expanded against `home` —
    the caller's seat home, passed explicitly (no default: a home-relative dest with no home
    names nowhere). None for a member with no declaration, or a home-relative dest without one."""
    for decl in MEMBER_INSTALL_DECLARATIONS.values():
        if decl.get("member") == member_id and isinstance(decl.get("dest"), str):
            dest = decl["dest"]
            if dest.startswith("~/"):
                return os.path.join(home, dest[2:]) if home else None
            return dest
    return None


def registered_closure(own_dirs: Iterable[str] = (), targets: Iterable[str] = ()) -> Closure:
    """The EXECUTED governance surface of one seat, as absolute locations: the directories its
    hestia-owned hooks run from (dir markers) and every hestia-owned hook its harness
    registration actually points at (exact paths). Built at gate runtime from what the
    harness REGISTERS (the caller reads the registration), unioned onto the declared closure
    — a seat whose registration points somewhere no declaration names is governed there too.
    Paths are realpath'd by the caller; a path of fewer than three segments is ignored rather
    than widened (`/home/x` would govern a whole home)."""
    dirs = tuple(seg for seg in (_segments(d) for d in own_dirs if isinstance(d, str))
                 if len(seg) >= 3)
    files = tuple(seg for seg in (_segments(t) for t in targets if isinstance(t, str))
                  if len(seg) >= 3)
    return Closure(dir_markers=dirs, exact_paths=files, source="registered")


def _failsafe_closure() -> Closure:
    out = LITERAL_FLOOR
    for _name, decl in sorted(MEMBER_INSTALL_DECLARATIONS.items()):
        extra = _closure_from_declaration(decl)
        if extra is not None:
            out = out.union(extra)
    return Closure(out.dir_markers, out.files_anywhere, out.files_hooks_only, out.exact_paths,
                   source="floor")


try:
    FAILSAFE_CLOSURE = _failsafe_closure()
except Exception:  # noqa: BLE001 — never let the derivation disarm the literal floor
    FAILSAFE_CLOSURE = LITERAL_FLOOR


def _closure_from_manifest(manifest: dict) -> Optional[Closure]:
    """Parse one plugin manifest's `closure` key. Returns None when absent/unusable —
    a malformed manifest contributes nothing (the floor still holds), never subtracts."""
    if not isinstance(manifest, dict):
        return None
    c = manifest.get("closure")
    if not isinstance(c, dict):
        return None
    try:
        return Closure(
            dir_markers=_seg_patterns(c.get("dirs") or ()),
            files_anywhere=tuple(f for f in (c.get("files") or ()) if isinstance(f, str)),
            files_hooks_only=tuple(f for f in (c.get("hooks_only_files") or ())
                                   if isinstance(f, str)),
            exact_paths=_seg_patterns(c.get("paths") or ()),
        )
    except Exception:
        return None


def _read_manifests_fs(plugins_root: str) -> dict:
    out = {}
    for name in sorted(os.listdir(plugins_root)):
        mp = os.path.join(plugins_root, name, "expects.json")
        try:
            with open(mp, "r", encoding="utf-8") as fh:
                out[name] = json.load(fh)
        except (OSError, ValueError):
            continue  # a plugin with no/broken manifest contributes nothing
    return out


def load_closure(plugins_root: Optional[str] = None,
                 manifest_reader: Optional[Callable[[], dict]] = None) -> Closure:
    """Assemble the closure: the fail-safe floor (LITERAL_FLOOR ∪ the install snapshot) ∪
    every plugin manifest's declared closure ∪ every manifest's install-derived surface.

    `manifest_reader` (tests, vault-backed readers) returns {plugin_name: manifest_dict}.
    Default reads plugins/*/expects.json beside this module. NEVER raises; total failure
    returns the floor (fail-safe), never an empty closure (fail-open)."""
    try:
        if manifest_reader is not None:
            manifests = manifest_reader()
        else:
            root = plugins_root or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
            manifests = _read_manifests_fs(root)
        if not isinstance(manifests, dict):
            return FAILSAFE_CLOSURE
        result = FAILSAFE_CLOSURE
        for _name, manifest in sorted(manifests.items()):
            for derive in (_closure_from_manifest, _closure_from_install_of):
                try:
                    extra = derive(manifest)
                except Exception:  # noqa: BLE001 — a bad manifest adds nothing, removes nothing
                    extra = None
                if extra is not None:
                    result = result.union(extra)
        return Closure(result.dir_markers, result.files_anywhere, result.files_hooks_only,
                       result.exact_paths, source="registry+floor")
    except Exception:
        return FAILSAFE_CLOSURE


def _closure_from_install_of(manifest: Any) -> Optional[Closure]:
    return _closure_from_install(manifest.get("install")) if isinstance(manifest, dict) else None


_DEFAULT_CLOSURE: Optional[Closure] = None


def default_closure() -> Closure:
    global _DEFAULT_CLOSURE
    if _DEFAULT_CLOSURE is None:
        _DEFAULT_CLOSURE = load_closure()
    return _DEFAULT_CLOSURE


# ── Bash write-position parsing ─────────────────────────────────────────────────────────────
#
# SUPPORTED GRAMMAR (REPAIR 2 — GPT fleet-review blocker 1). The classifier resolves write
# positions for SIMPLE COMMANDS with recognized verbs and LITERAL arguments, joined by `;`
# `&&` `||` `|` `&`. Literal assignment positions contribute a UNION of possible values,
# regardless of branch, pipeline, prefix or subshell execution order; references resolve
# transitively and unquoted whitespace can split a value into multiple words. This deliberately
# over-approximates later and skipped assignments rather than guessing which one ran. Any IFS
# token or a glob-bearing value makes the affected expansion AMBIGUOUS instead:
# if it reaches a write position, the whole act refuses unconditionally. Quote boundaries have
# already been erased here, so double-quoted forms take that conservative path too; read-only
# uses are unaffected. A leading `cd <literal dir>` adjusts the effective cwd for relative write
# targets that FOLLOW it. Everything else is OUT OF GRAMMAR and its write set is undecidable:
#   * an unresolved substitution/variable in a WRITE position (`> $VAR`, `> $(cmd)`);
#   * an unmodelled shell block / conditional (`{ }`, function, select, arithmetic);
#   * `bash -c` / `sh -c` / `eval` — the write happens inside an opaque string;
#   * an unreadable `git apply` / `git am` / `patch` input — the write set lives in CONTENT.
# An out-of-grammar command is classified "write" (rule RULE_OUT_OF_GRAMMAR) IFF closure
# vocabulary appears in a write-capable position (including inside a `-c`/`eval` string, which
# is re-tokenized for the scan); otherwise it stays "none". Read-only heads and sources do not
# make an unrelated destination governed; unknown commands and bare unresolved destinations
# retain the deliberate fail-closed stance for indirection. Reads are unaffected: a `>` inside
# a QUOTED argument or heredoc body never creates a write target.
_PUNCT = "();<>|&"
# The alphabet `_tokenize` actually hands shlex — "\n" is in it (#463). `_is_punct` keys on
# THIS, not on `_PUNCT`: a token shlex assembled out of this alphabet must never read back as
# an ordinary word, or it is appended to the running simple command as an argument.
_PUNCT_CHARS = _PUNCT + "\n"
# BASH'S OPERATOR TABLE, and why it has to exist here (#496, GPT not-same review of the
# first #463 fix). shlex's `punctuation_chars` mode FUSES adjacent punctuation into one
# token — `\n\n`, `;\n`, `\n;`, `\n&&`, `\n>`, `);`, `()` are each a SINGLE token. That
# fusion is a shlex artifact, not a bash rule: bash emits maximal operators from exactly
# this table and nothing else. Every fused spelling was absent from `_SEPARATORS` and, not
# being a separator, was appended to the current simple command — so the boundary vanished
# and the write behind it went unseen again, one token wider than #463:
#
#     printf hi\ncp /tmp/evil <closure>    -> DENY   (#463, closed by the newline token)
#     printf hi\n\ncp /tmp/evil <closure>  -> ALLOW  (#496: one blank line and it is back)
#
# RE-SPLITTING, NOT A WIDER `_SEPARATORS`. A set of fused spellings is a list the next
# fusion outgrows — `\n\n\n` and `\n>` are already outside the four the review named. The
# operator table is CLOSED: bash has no other operators, so restoring bash's own token
# boundaries settles the class instead of enumerating it. It also keeps shlex the SOLE
# quote model (#485's hazard, which the caller's docstring warns of in those words): we
# re-split tokens shlex has ALREADY resolved to unquoted punctuation and never look at raw
# text. And because everything routes back through the EXISTING separator arm, no second
# arm exists to fall out of state parity with it — the fused `);` that carried a `< file`
# preimage past a boundary now hits the one arm that already resets `stdin_src`.
#
# Longest-first, because these are maximal munch: `>>` must not become `>` `>`, and `>&`
# must not become `>` `&` — that would split an fd-dup off its fd and lose `2>&1`.
_OPERATORS = tuple(sorted(
    {";;", "<<<", "&>>", "<<", ">>", "<&", ">&", "<>", ">|", "&>", "&&", "||", "|&",
     ";", "&", "|", "<", ">", "(", ")", "\n"},
    key=len, reverse=True))
# "\n" IS A SEPARATOR AND IT IS EMITTED AS ONE (#463). It was listed here before and
# matched NOTHING, because the tokenizer let shlex treat a newline as whitespace and shlex
# never emits whitespace as a token. Every line after the first therefore arrived as
# ARGUMENTS to line one's head, so a benign head hid every write behind it:
#
#     cp /tmp/evil <closure>/x.py            -> DENY   (positive control)
#     printf hi\ncp /tmp/evil <closure>/x.py -> ALLOW  (#463: same write, invisible)
#
# A silent write to the code that decides writes is the one class worse than a false
# refusal. `_tokenize` now removes "\n" from shlex's whitespace set and adds it to the
# punctuation set, so it arrives here as its own token and this entry finally matches.
# Each entry is one bash operator, and `_tokenize` guarantees they arrive that way: it
# re-splits shlex's fused punctuation runs, so `;\n` reaches here as `;` then `\n` and both
# match. Without that guarantee this set would need every fused spelling, which is not a
# finite thing to maintain (#496).
_SEPARATORS = frozenset({";", "&&", "||", "|", "|&", "&", "(", ")", ";;", "\n"})
_WRAPPERS = frozenset({"sudo", "doas", "env", "command", "builtin", "exec", "nohup", "nice", "time",
                       "stdbuf"})
_ASSIGN_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*\+?=")
# Shell-block / control-flow keywords: a simple command headed by one of these means the line
# is a compound construct the write-position parser does not model — out of grammar.
_SHELL_BLOCK_KEYWORDS = frozenset({
    "if", "then", "elif", "else", "fi", "while", "until", "for", "do", "done",
    "case", "esac", "function", "select", "{", "}", "((", "[[",
})
# ── Control-flow strip (FP12, ported 2026-09-04) ─────────────────────────────────────────
# The comment above says control flow "can hide or gate a write". It cannot HIDE one: the
# body of `for f in a b; do cp x GATE; done` arrives at _flush_simple_command as its own
# segment (`do cp x GATE`) because `;`/`\n` are separators — the keyword only stopped this
# parser from LOOKING at it. Refusing every segment headed by a keyword therefore bought no
# safety on the write side and cost every read-only loop that names a governance path: the
# shape of 20 of 20 false positives in one claude-code session (2026-09-03), each minting an
# escalation, each withdrawn. Auditing the gate's own deployment necessarily enumerates
# governance paths, and enumerating anything across N files is a `for` loop.
#
# The remedy is the one the shell classifier proved for FP12 (2026-08-07): strip the
# keyword and resolve what follows. `do`/`then`/`else` prefix a body that runs; `if`/
# `elif`/`while`/`until` prefix a CONDITION that runs (so `if cp x GATE; then …` still
# refuses on the cp); a bare closer, a `for VAR [in WORDS]` header, or a `case WORD in`
# header runs nothing — the words are data, globbed at most. Every other block shape
# (`{ }`, `((`, `[[`, `function`, `select`, a `case` ARM) stays unmodelled and out of
# grammar: None here is still a refusal, so nothing that was closed opens.
#
# COPIED from hestia_shell_classifier.py rather than imported. That module is no longer on
# any seat's decision path after the single-gate collapse (#870 — reachable only when THIS
# module failed to import), and the closure is loaded standalone through the authority
# bootstrap; an import edge back to an orphaned module is a load-order hazard for the one
# file that must always load. The closure is now the canonical home of the strip. The
# guard against the two copies drifting is test_control_flow_strip_matches_classifier in
# hestia_governance_closure_test.py — the same "fail-safe literal + drift test" idiom
# hestia_gate_core uses for GOVERNANCE_FILES.
_CONTROL_FLOW_BODY = frozenset({"do", "then", "else"})            # remainder is the body
_CONTROL_FLOW_COND = frozenset({"if", "elif", "while", "until"})  # remainder EXECUTES
_CONTROL_FLOW_CLOSE = frozenset({"done", "fi", "esac"})          # a closer runs nothing
_FOR_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\Z")


def _control_flow_remainder(parts: list):
    """Strip leading shell control-flow keywords from ONE segment.

    Returns the remaining command tokens to resolve; [] for a segment that runs NO
    command (bare closer, `for VAR [in WORDS]` header, `case WORD in` header); or None
    for a keyword shape this grammar does not model — which the caller MUST treat as out
    of grammar, because unparseable input is a write.
    """
    p = list(parts)
    while p:
        w = p[0]
        if w in _CONTROL_FLOW_BODY or w in _CONTROL_FLOW_COND:
            p.pop(0)
            continue
        if w in _CONTROL_FLOW_CLOSE:
            return [] if len(p) == 1 else None
        if w == "for":
            if (len(p) >= 2 and _FOR_NAME.match(p[1])
                    and p[1] not in _CONTROL_FLOW_BODY
                    and p[1] not in _CONTROL_FLOW_COND
                    and p[1] not in _CONTROL_FLOW_CLOSE and p[1] != "in"
                    and (len(p) == 2 or p[2] == "in")):
                return []
            return None
        if w == "case":
            return [] if len(p) == 3 and p[2] == "in" else None
        return p
    return []


# Interpreters whose `-c` operand is an opaque program string (out of grammar when `-c` given).
_SUBSHELL_CMDS = frozenset({"bash", "sh", "dash", "zsh", "ksh", "mksh", "busybox"})


class _OpaqueWriter(Exception):
    """A command whose write set is unknowable and must refuse unconditionally."""
    def __init__(self, source: str = "stdin"):
        self.source = source


def _patch_write_targets(src_path: str, cwd=None) -> list:
    """Extract write targets from unified/context headers, normal/ed `Index:` names,
    header-only `diff --git` paths, and git `rename to`/`copy to`. `cwd` resolves only the
    patch source; the paths inside the diff stay as written. Raises _OpaqueWriter when the
    file cannot be read or a git header cannot be parsed — the caller fails closed."""
    try:
        with open(os.path.expanduser(_join_eff(cwd or "", src_path)), "r", encoding="utf-8",
                  errors="replace") as fh:
            text = fh.read(1_048_576)
    except OSError:
        raise _OpaqueWriter(src_path)
    out = []
    for ln in text.splitlines():
        if ln.startswith(("+++ ", "--- ")):
            p = ln[4:].split("\t")[0].strip()
            if not p or p == "/dev/null":
                continue
            if p.startswith(("a/", "b/")):
                p = p[2:]
            out.append(p)
        elif ln.startswith(("rename to ", "copy to ")):
            out.append(ln.split(" to ", 1)[1].strip())
        elif ln.startswith("Index: "):
            out.append(ln[7:].split("\t")[0].strip())  # patch takes a normal/ed diff's target here
        elif ln.startswith("diff --git "):
            # Header-only git hunks (empty new/deleted file, mode change) have no ---/+++ line.
            rest = ln[11:].strip()
            m = re.match(r'(?:a/)?(.+?) (?:b/)?(\1)$', rest) or re.match(r'a/(\S+) b/(\S+)$', rest)
            if not m:
                raise _OpaqueWriter("unparsed diff --git header")
            out.extend([m.group(1), m.group(2)])
        elif ln.startswith("*** ") and not _CTX_RANGE.match(ln):
            p = ln[4:].split("\t")[0].strip()  # context diff old name
            if p and p != "/dev/null":
                out.append(p[2:] if p.startswith(("a/", "b/")) else p)
    return out


_CTX_RANGE = re.compile(r"^\*\*\* \d+(?:,\d+)? \*\*\*\*\s*$")


class _OutOfGrammar(Exception):
    """Internal signal with any concrete targets found before undecidable variants."""
    def __init__(self, targets=()):
        super().__init__()
        self.targets = list(targets)


def _is_punct(tok: str) -> bool:
    return bool(tok) and all(ch in _PUNCT_CHARS for ch in tok)


def _split_operator_run(tok: str) -> list:
    """Split one fused punctuation run into the bash operators it actually is.

    shlex hands back `');'` where bash emits `)` then `;`. Maximal munch against
    `_OPERATORS`, longest first.

    The `raise` is unreachable by construction: every single character of `_PUNCT_CHARS` is
    itself a 1-character operator, so the scan always makes progress. That closure is the
    load-bearing part and it is PINNED as a test rather than assumed here, because a set
    whose producer can emit a value it does not cover is exactly the defect that produced
    #463. If the closure is ever broken, this raises, the caller turns a tokenizer failure
    into the fail-closed unparseable posture, and no unsplit run is ever passed through as
    if it were a word.
    """
    out, i, n = [], 0, len(tok)
    while i < n:
        for op in _OPERATORS:
            if tok.startswith(op, i):
                out.append(op)
                i += len(op)
                break
        else:
            raise ValueError("operator run %r has no operator at offset %d" % (tok, i))
    return out


def _has_subst(tok: str) -> bool:
    """A token carrying a shell substitution/variable — `$VAR`, `${...}`, `$(...)`, or a
    backtick. In a WRITE position this makes the destination unresolvable (out of grammar)."""
    return isinstance(tok, str) and ("$" in tok or "`" in tok)


def _join_eff(eff: str, target: str) -> str:
    """Resolve a relative write target against the cd-tracked effective cwd. Absolute/`~`
    targets are returned unchanged; an empty accumulator leaves the target untouched (the
    caller's real cwd still applies in Closure.match)."""
    if not isinstance(target, str) or not target:
        return target
    if not eff or os.path.isabs(target) or target.startswith("~"):
        return target
    return os.path.normpath(os.path.join(eff, target))


_OOG_GIT_READS = frozenset({
    "show", "diff", "log", "rev-list", "grep", "ls-files", "cat-file", "rev-parse",
    "status", "describe", "branch", "remote", "config",
})
_OOG_READ_HEADS = frozenset({
    "grep", "cat", "diff", "head", "tail", "ls", "echo", "printf", "pwd", "test",
    "true", "false", "cd",
})
_OOG_WRITE_HEADS = frozenset({
    "cp", "mv", "install", "rsync", "ln", "tee", "dd", "truncate", "chmod", "chown",
    "chgrp", "touch", "rm", "unlink", "rmdir", "shred", "sed", "git",
})


def _oog_redirects(words: list) -> list:
    out = []
    for i, t in enumerate(words[:-1]):
        nxt = words[i + 1]
        if ">" in t and "<" not in t and not _is_punct(nxt) and not nxt.isdigit():
            command_sub = ("$(" in nxt or "`" in nxt
                           or (nxt == "$" and i + 2 < len(words) and words[i + 2] == "("))
            if command_sub:
                out.extend(t for t in words if not _is_punct(t))
            else:
                out.append(nxt)
    return out


def _oog_simple_targets(words: list) -> list:
    stripped = _strip_wrappers(words)
    if not stripped:
        return []
    head = os.path.basename(stripped[0])
    if head in _SHELL_BLOCK_KEYWORDS:
        remainder = _control_flow_remainder(stripped)
        if remainder is None or (remainder and remainder[0] in _SHELL_BLOCK_KEYWORDS):
            raise _OutOfGrammar()
        if head == "for" and not remainder:
            return [t for t in stripped[1:] if not _is_punct(t)]
        return _oog_simple_targets(remainder) if remainder else []
    if head in _SUBSHELL_CMDS or head == "eval":
        return []
    if head in _OOG_READ_HEADS:
        return []
    if head == "sed":
        # Read-only only when no in-place flag in ANY spelling (-i, -i.bak, -Ei, --in-place[=])
        # and no script can write (`w`/`W` command, s///w flag, or an unread -f script file).
        sargs = stripped[1:]
        if any(a.startswith("--in-place") or (a[:1] == "-" and a[1:2] != "-" and "i" in a[1:])
               for a in sargs):
            try:
                out = _command_write_targets(words)
            except Exception:
                out = []
            return out or [t for t in words if not _is_punct(t)]
        scripts, j = [], 0
        while j < len(sargs):
            a = sargs[j]
            if a in ("-f", "--file") or a.startswith("--file=") or (a[:1] == "-" and a[1:2] != "-" and "f" in a[1:]):
                return [t for t in words if not _is_punct(t)]
            if a in ("-e", "--expression") or (a[:1] == "-" and a[1:2] != "-" and a.endswith("e")):
                if j + 1 < len(sargs):
                    scripts.append(sargs[j + 1])
                j += 2
                continue
            if a.startswith("--expression="):
                scripts.append(a.split("=", 1)[1])
            elif a[:1] == "-" and a[1:2] != "-" and "e" in a[1:]:
                scripts.append(a[a.index("e", 1) + 1:])
            elif a in ("-l", "--line-length"):
                j += 2
                continue
            elif a[:1] != "-" and not scripts:
                scripts.append(a)
            j += 1
        if any(c in sc for sc in scripts for c in "wW"):
            return [t for t in words if not _is_punct(t)]
        return []
    if head == "git":
        i = 0
        args = stripped[1:]
        config_override = False   # -c / --config-env can name a program (diff.external, pager)
        while i < len(args):
            if args[i] in ("-c", "--config-env") or args[i].startswith(("--config-env=", "-c")):
                config_override = True
            if args[i] in ("-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"):
                i += 2
                continue
            if args[i].startswith("-"):
                i += 1
                continue
            break
        if i < len(args) and args[i] in _OOG_GIT_READS:
            rest = args[i + 1:]
            writes = config_override or any(
                a.startswith(("--output", "-O", "--open-files-in-pager")) for a in rest)
            if args[i] == "config" and any(
                    a in ("-f", "--file") or a.startswith(("--file=", "-f")) for a in rest):
                writes = True
            if not writes:
                return []
            return [t for t in words if not _is_punct(t)]
    try:
        out = _command_write_targets(words)
    except _OutOfGrammar:
        raise
    except Exception:   # _OpaqueWriter et al.: every token stays visible to the vocab scan
        return [t for t in words if not _is_punct(t)]
    if any(isinstance(t, str) and t.startswith("$") and "/" not in t for t in out):
        return [t for t in words if not _is_punct(t)] + out
    if out or head in _OOG_WRITE_HEADS:
        return out
    return [t for t in words if not _is_punct(t)]


def _oog_tokens(toks: list) -> list:
    out, cur = [], []
    for t in toks:
        if t in _SEPARATORS:
            out.extend(_oog_redirects(cur))
            out.extend(_oog_simple_targets(cur))
            cur = []
        else:
            cur.append(t)
    out.extend(_oog_redirects(cur))
    out.extend(_oog_simple_targets(cur))
    return out


def _strip_inert_heredoc_bodies(command: str) -> str:
    """Drop only heredoc bodies proven to be data for a read-only consumer."""
    lines = command.split("\n")
    out, i = [], 0
    while i < len(lines):
        line = lines[i]
        matches = list(_HEREDOC_OP.finditer(line))
        out.append(line)
        i += 1
        plain_line = not any(mark in line for mark in ("|", "<(", ">(", "$(", "`"))
        for match in matches:
            body_start = i
            delim = match.group(2)
            while i < len(lines) and lines[i].strip() != delim:
                i += 1
            body = lines[body_start:i]
            if i < len(lines):
                i += 1
            inert = False
            if plain_line and (match.group(1) or
                               not any("$(" in text or "`" in text for text in body)):
                try:
                    before = _tokenize(line[:match.start()])
                    start = 0
                    for j, token in enumerate(before):
                        if token in _SEPARATORS:
                            start = j + 1
                    stripped = _strip_wrappers(before[start:])
                    inert = bool(stripped) and os.path.basename(stripped[0]) in _OOG_READ_HEADS
                except Exception:
                    inert = False
            if not inert:
                out.extend(body)
    return "\n".join(out)


def _vocab_tokens(command: str, _depth: int = 0) -> list:
    """Write-capable tokens for the out-of-grammar path, not every read-only mention."""
    if _depth > 4:
        return command.split()
    if _has_ansi_c_quote(command):
        return command.split()
    try:
        stripped = _strip_inert_heredoc_bodies(command)
        retained_body = stripped != _strip_heredoc_bodies(command)
        toks = _tokenize(stripped)
    except Exception:
        return command.split()
    if "$(" in command or "`" in command:
        return ([t for t in toks if not _is_punct(t)]
                + (command.split() if retained_body else []))
    try:
        out = _oog_tokens(toks)
    except _OutOfGrammar:
        out = [t for t in toks if not _is_punct(t)]
    # An assignment-only segment has no command word, so _oog_tokens drops it -- but its value
    # is what an unresolved $NAME (word-split, unresolvable, ...) expands to. Keep it visible.
    out.extend(t for t in toks if isinstance(t, str) and _ASSIGN_RE.match(t))
    for i, t in enumerate(toks):
        base = os.path.basename(t) if isinstance(t, str) else ""
        if base in _SUBSHELL_CMDS or base == "eval":
            for k in range(i + 1, len(toks)):
                s = toks[k]
                if isinstance(s, str) and s.startswith("-"):
                    continue
                if isinstance(s, str) and s:
                    try:
                        out.extend(_vocab_tokens(s, _depth + 1))
                    except Exception:
                        out.append(s)
                    for a in toks[k + 1:]:
                        if isinstance(a, str) and a in _SEPARATORS:
                            break
                        if isinstance(a, str) and not _is_punct(a):
                            out.append(a)
                break
    if retained_body:
        out.extend(command.split())
    return out


_LITERAL_VAR = re.compile(r"\$(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))")


_IFS_WORD = re.compile(r"(?<![A-Za-z0-9_])IFS(?![A-Za-z0-9_])")
_DYNAMIC_VARS = frozenset({
    "PWD", "OLDPWD", "RANDOM", "SRANDOM", "SECONDS", "LINENO", "BASHPID", "REPLY",
    "EPOCHSECONDS", "EPOCHREALTIME", "PPID", "UID", "EUID", "GROUPS", "HISTCMD", "OPTIND",
    "OPTARG", "IFS", "PIPESTATUS", "FUNCNAME", "HOSTNAME",
})
_LITERAL_VARIANT_LIMIT = 256
# Shell argv cannot contain NUL, so this marker cannot collide with a literal command word.
_AMBIGUOUS_LITERAL = "\x00hestia-ambiguous-literal\x00"


def _literal_assignment_values(toks: list) -> dict:
    """Collect possible values from literal assignments and literal here-string reads."""
    values = {}

    def record(tok):
        m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)=(.*)$", tok)
        if not m:
            return
        name, value = m.groups()
        if name not in _DYNAMIC_VARS and not name.startswith(("BASH", "COMP_")):
            values.setdefault(name, []).append(value)

    def flush(segment):
        if not segment:
            return
        words = segment
        if words[0] in _SHELL_BLOCK_KEYWORDS:
            words = _control_flow_remainder(words)
            if not words:
                return
        if words[0] in {"export", "readonly", "declare", "typeset", "local"}:
            for tok in words[1:]:
                record(tok)
            return
        for tok in words:
            if not _ASSIGN_RE.match(tok):
                break
            record(tok)
        if words[0] == "read" and "<<<" in words:
            k = words.index("<<<")
            names = [t for t in words[1:k] if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", t)]
            if names and k + 1 < len(words):
                if len(names) > 1 or "-a" in words[1:k]:
                    for name in names:
                        values.setdefault(name, []).append(_AMBIGUOUS_LITERAL)
                else:
                    values.setdefault(names[-1], []).append(words[k + 1])
        elif words[0] == "read":
            names = [t for t in words[1:] if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", t)]
            for name in names:
                if name in values:
                    values[name].append(None)

    cur = []
    for tok in toks:
        if tok in _SEPARATORS:
            flush(cur)
            cur = []
        else:
            cur.append(tok)
    flush(cur)
    return values


def _expand_literal_text(text: str, values: dict, stack=()) -> list:
    pieces = [""]
    end = 0
    for match in _LITERAL_VAR.finditer(text):
        name = match.group(1) or match.group(2)
        replacements = None
        if name in values and name not in _DYNAMIC_VARS:
            if name in stack:
                replacements = ["${" + name + "}"]
            else:
                replacements = []
                for raw in values[name]:
                    if raw is None:
                        replacements.append("${" + name + "}")
                        continue
                    residue = _LITERAL_VAR.sub("", raw)
                    if any(c in residue for c in "*?["):
                        replacements.append(_AMBIGUOUS_LITERAL + raw + _AMBIGUOUS_LITERAL)
                        continue
                    if any(c in residue for c in "$`{~"):
                        replacements.append("${" + name + "}")
                        continue
                    replacements.extend(_expand_literal_text(raw, values, stack + (name,)))
                replacements = list(dict.fromkeys(replacements))
        if replacements is None:
            replacements = [match.group(0)]
        literal = text[end:match.start()]
        pieces = [prefix + literal + replacement
                  for prefix in pieces for replacement in replacements]
        if len(pieces) > _LITERAL_VARIANT_LIMIT:
            raise _OpaqueWriter("literal-expansion")
        end = match.end()
    suffix = text[end:]
    return [piece + suffix for piece in pieces]


def _literal_token_variants(toks: list, values: dict, ifs_touched: bool) -> list:
    """Expand literals, marking IFS/glob ambiguity for the write-position checks."""
    variants = [[]]
    for tok in toks:
        if _ASSIGN_RE.match(tok) or _is_punct(tok):
            expansions = [[tok]]
        else:
            expansions = []
            for text in _expand_literal_text(tok, values):
                if text == tok:
                    expansions.append([tok])
                    continue
                words = text.split() or [""]
                if ifs_touched or _AMBIGUOUS_LITERAL in text:
                    words = [_AMBIGUOUS_LITERAL + word + _AMBIGUOUS_LITERAL for word in words]
                expansions.append(words)
        variants = [variant + expansion for variant in variants for expansion in expansions]
        if len(variants) > _LITERAL_VARIANT_LIMIT:
            raise _OpaqueWriter("literal-expansion")
    return variants


def _tokenize(cmd: str) -> list:
    """Tokenize a command, with NEWLINES and COMMENT MARKERS visible to the caller.

    TWO HOLES, ONE CAUSE, CLOSED HERE (#463, measured 2026-08-18):

      `printf hi\ncp /tmp/evil <closure>/x.py`   was permitted — shlex counts a newline as
      whitespace, so the second line became arguments to `printf` and the `cp` was never a
      head. The 2026-08-10 fix for this lived in the caller's own text splitter; the
      2026-08-13 consolidation moved classification here and left the splitter behind, so
      the hole reopened in the module that replaced it.

      `echo a#b; cp /tmp/evil <closure>/x.py`    was permitted — shlex's `commenters` eats
      from `#` to end of LINE, and the `;` sits on that line, so the comment swallowed the
      separator and the write with it. No newline was needed for that one.

    ONE QUOTE MODEL, DELIBERATELY. The obvious repair is to pre-split the raw text on
    unquoted newlines, and the caller's `_command_lines` does exactly that — correctly, with
    its own hand-written quote walk. Porting that walk here would put TWO quote models in one
    classifier, and the day they disagree about where a quote ends is the day the disagreement
    is a bypass (that is #485's class, and the caller's own docstring warns of it in those
    words). So the newline is handed to shlex instead: removed from `whitespace`, added to
    `punctuation_chars`. shlex keeps deciding what is quoted, and a QUOTED newline stays data
    inside its token exactly as before — verified, not assumed.

    COMMENTS ARE NOT STRIPPED, and that is a considered fail-closed trade. Dropping tokens
    from a `#` to the next newline would be the faithful bash rule, but after tokenization a
    token beginning with `#` cannot be distinguished from a QUOTED one (`echo "#x"`), and
    dropping on that guess would make everything after a quoted `#` invisible — trading a
    false refusal for a silent write, which is the wrong direction for this module. Left in,
    after a separator, a comment's words become an ordinary simple command whose head is `#`;
    a same-line trailing comment instead becomes extra positional arguments to the preceding
    command. Last-positional write verbs therefore treat the whole set as write targets when a
    `#` token appears, so a comment's last word cannot hide a governed source. The residual cost
    is a comment containing a redirect (`# write with > here`) raising a phantom write target and
    refusing a benign command. That is a false POSITIVE, it fails closed, and it is preferred.
    `a#b` is unaffected: shlex keeps a mid-word `#` attached, so it never opens anything.
    """
    lex = shlex.shlex(cmd, posix=True, punctuation_chars=_PUNCT_CHARS)
    lex.whitespace_split = True
    # Newline must not be whitespace, or it is consumed before it can be punctuation.
    lex.whitespace = " \t\r\f\v"
    # shlex's comment rule eats the separator with the comment; see the docstring.
    lex.commenters = ""
    out = []
    for tok in lex:
        # Only runs shlex ITSELF resolved to unquoted punctuation are re-split, so shlex
        # remains the sole quote model: a quoted word is never re-examined here.
        out.extend(_split_operator_run(tok) if _is_punct(tok) else [tok])
    return out


# Environment prefixes are executable semantics, not decoration (#1360): loader/startup
# variables can make a nominal reader run code, PATH selects the program, and an allowlist
# does not need another patch whenever a new loader variable is named. Locale and display
# facts do not select code or a destination. Everything else is out of grammar.
_SAFE_ENV_NAMES = frozenset({"LANG", "TZ", "TERM", "COLUMNS", "LINES"})


def _safe_env_assignment(word: str) -> bool:
    name = re.split(r"\+?=", word, maxsplit=1)[0]
    return name.startswith("LC_") or name in _SAFE_ENV_NAMES


def _strip_wrappers(words: list) -> list:
    words = list(words)
    for _ in range(8):  # bounded; wrappers nest shallowly
        while words and _ASSIGN_RE.match(words[0]):
            # A prefix always changes its child's environment. A standalone assignment
            # reaches later children only when that name is already exported; shell
            # temporaries such as r=$(...) stay in grammar.
            if (not _safe_env_assignment(words[0])
                    and (len(words) > 1
                     or re.split(r"\+?=", words[0], maxsplit=1)[0] in os.environ)):
                raise _OutOfGrammar()
            words.pop(0)
        if not words:
            return words
        head = os.path.basename(words[0])
        if head in _WRAPPERS:
            if head == "env" and len(words) > 1 and words[1].startswith("-"):
                # env -S hides a new argv in one word; -C changes the write cwd. Rather
                # than stripping an option table as if every option were inert, keep all
                # env options out of grammar. `env NAME=value command` stays in grammar.
                raise _OutOfGrammar()
            words.pop(0)
            while words and words[0].startswith("-"):
                opt = words.pop(0)
                if head == "sudo" and opt in ("-u", "-g") and words:
                    words.pop(0)
            continue
        if head == "timeout":
            words.pop(0)
            while words and words[0].startswith("-"):
                opt = words.pop(0)
                if opt in ("-k", "--kill-after", "-s", "--signal") and words:
                    words.pop(0)
            if words and re.match(r"^\d", words[0]):
                words.pop(0)
            continue
        return words
    return words


def _positionals(args: list, opts_with_value: tuple = ()) -> list:
    out, i, literal = [], 0, False
    while i < len(args):
        a = args[i]
        if not literal and a == "--":
            literal = True
            i += 1
            continue
        if not literal and a.startswith("-") and a != "-":
            if a in opts_with_value:
                i += 2
                continue
            i += 1
            continue
        out.append(a)
        i += 1
    return out


def _opt_value(args: list, *names: str) -> Optional[str]:
    for i, a in enumerate(args):
        if a in names and i + 1 < len(args):
            return args[i + 1]
        for n in names:
            if n.startswith("--") and a.startswith(n + "="):
                return a[len(n) + 1:]
            if not n.startswith("--") and a.startswith(n) and not a.startswith("--") and len(a) > len(n):
                return a[len(n):]
    return None


# ── #1348: verbs that write through an option, an output operand, a script, or their input ──
#
# The model above knew the classic writers by their operands. Verbs that hide their output in
# an OPTION (`sort -o F`), an OUTPUT OPERAND (`uniq IN OUT`), their own SCRIPT (`sed 'w F'`)
# or by REPLACING THE INPUT (`gzip F`) were read positions, so they wrote gate files as reads.
#
# Two review rounds (Codex, #1349) showed that patching option SPELLINGS one at a time keeps
# missing variants: attached values, later clusters, optional `=ARG`s, GNU's unique-prefix
# abbreviations. So each modelled verb now has an OPTION TABLE and a real parser, and anything
# the parser cannot account for is OUT OF GRAMMAR. A table is the whole statement of what we
# understand about that verb; what is not in it is not guessed at.

_FLAG, _RD, _WR, _EXEC, _OPT_RD, _OPT_WR = "flag", "read", "write", "exec", "opt-read", "opt-write"


def _parse_opts(args: list, short: dict, long: dict):
    """GNU getopt_long-style parse of `args` against a verb's table.

    short: {letter: kind}; long: {name-without-dashes: kind}. Kinds: _FLAG (no value),
    _RD / _WR (required value, read / written), _OPT_RD / _OPT_WR (optional value, only when
    attached: `-iSUF`, `--name=V`), _EXEC (runs something: out of grammar).
    Long names match exactly or by UNIQUE prefix, as getopt_long does (`--out=F` is
    `--output=F`). Returns (writes, positionals, seen, values): written values, operands,
    canonical option keys present, and {key: [values]} for every valued option.
    Raises _OutOfGrammar on an unknown or ambiguous option, a missing value, or an _EXEC one."""
    writes, pos, seen, values = [], [], set(), {}
    i = 0
    while i < len(args):
        a = args[i]
        if a == "--":
            pos.extend(args[i + 1:])
            break
        if a.startswith("--"):
            name, eq, val = a[2:].partition("=")
            if name in long:
                key = name
            else:
                cands = [n for n in long if name and n.startswith(name)]
                if len(cands) != 1:
                    raise _OutOfGrammar()
                key = cands[0]
            kind = long[key]
            seen.add("--" + key)
            if kind == _EXEC:
                raise _OutOfGrammar()
            if kind == _FLAG:
                if eq:
                    raise _OutOfGrammar()
            elif kind in (_RD, _WR):
                if not eq:
                    if i + 1 >= len(args):
                        raise _OutOfGrammar()
                    val = args[i + 1]
                    i += 1
                values.setdefault("--" + key, []).append(val)
                if kind == _WR:
                    writes.append(val)
            else:  # optional value, attached only; a bare occurrence is recorded as None
                values.setdefault("--" + key, []).append(val if eq else None)
                if eq and kind == _OPT_WR:
                    writes.append(val)
            i += 1
            continue
        if a.startswith("-") and len(a) > 1:
            body, j = a[1:], 0
            while j < len(body):
                ch = body[j]
                kind = short.get(ch)
                if kind is None:
                    raise _OutOfGrammar()
                seen.add("-" + ch)
                if kind == _EXEC:
                    raise _OutOfGrammar()
                if kind == _FLAG:
                    j += 1
                    continue
                val = body[j + 1:]
                if kind in (_OPT_RD, _OPT_WR):
                    # Per occurrence: a bare one is recorded as None, so a repeat that names a
                    # file cannot hide it (`gawk -p/tmp/p -p`; Codex, #1349 round 6).
                    values.setdefault("-" + ch, []).append(val or None)
                    if val and kind == _OPT_WR:
                        writes.append(val)
                    break
                if not val:
                    if i + 1 >= len(args):
                        raise _OutOfGrammar()
                    val = args[i + 1]
                    i += 1
                values.setdefault("-" + ch, []).append(val)
                if kind == _WR:
                    writes.append(val)
                break
            i += 1
            continue
        pos.append(a)
        i += 1
    return writes, pos, seen, values


def _table(flags: str = "", **kinds) -> dict:
    """Short table: every letter of `flags` is a flag; kwargs map kind -> letters."""
    t = {ch: _FLAG for ch in flags}
    for kind, letters in kinds.items():
        for ch in letters:
            t[ch] = {"rd": _RD, "wr": _WR, "ex": _EXEC, "ord": _OPT_RD, "owr": _OPT_WR}[kind]
    return t


def _ltable(flags: str = "", **kinds) -> dict:
    """Long table: space-separated names per kind."""
    t = {n: _FLAG for n in flags.split()}
    for kind, names in kinds.items():
        for n in names.split():
            t[n] = {"rd": _RD, "wr": _WR, "ex": _EXEC, "ord": _OPT_RD, "owr": _OPT_WR}[kind]
    return t


_COMMON_LONG = "help version"

_SORT = (_table("bdfgiMhnRrVcCmsuz", rd="ktS", wr="oT"),
         _ltable("ignore-leading-blanks dictionary-order ignore-case general-numeric-sort "
                 "ignore-nonprinting month-sort human-numeric-sort numeric-sort random-sort "
                 "reverse version-sort merge stable unique zero-terminated debug " + _COMMON_LONG,
                 ord="check", rd="sort key field-separator buffer-size parallel batch-size "
                 "random-source files0-from", wr="output temporary-directory",
                 ex="compress-program"))
_UNIQ = (_table("cdDiuz", rd="fsw"),
         _ltable("count repeated ignore-case unique zero-terminated " + _COMMON_LONG,
                 ord="all-repeated group", rd="skip-fields skip-chars check-chars"))
_SPLIT = (_table("dxeu", rd="abClnt"),
          _ltable("elide-empty-files unbuffered verbose " + _COMMON_LONG,
                  ord="numeric-suffixes hex-suffixes",
                  rd="suffix-length bytes line-bytes lines number separator additional-suffix",
                  ex="filter"))
_CSPLIT = (_table("ksqz", rd="bn", wr="f"),
           _ltable("keep-files quiet silent elide-empty-files suppress-matched " + _COMMON_LONG,
                   rd="suffix-format digits", wr="prefix"))
_CURL = (_table("sSLfkiIvGNqgjlnBZMVhJRp0123456#O", rd="XHduAebmErTwxUCFyYzQtP",
                wr="ocD", ex="K"),
         _ltable("silent show-error location location-trusted fail fail-with-body fail-early "
                 "insecure include head verbose get no-buffer compressed http1.0 http1.1 http2 "
                 "http3 ipv4 ipv6 globoff remote-header-name remote-time progress-bar "
                 "no-progress-meter create-dirs ssl ssl-reqd tlsv1.2 tlsv1.3 disable raw "
                 "remote-name remote-name-all no-keepalive path-as-is " + _COMMON_LONG,
                 rd="request header data data-raw data-binary data-urlencode user user-agent "
                 "referer cookie max-time connect-timeout cert key cacert range upload-file "
                 "write-out proxy proxy-user continue-at form form-string retry retry-delay "
                 "retry-max-time json url max-filesize resolve interface oauth2-bearer tls-max "
                 "limit-rate speed-limit speed-time max-redirs",
                 wr="output dump-header cookie-jar trace trace-ascii stderr libcurl etag-save "
                 "hsts alt-svc output-dir", ex="config"))
_WGET = (_table("qvSNcxkpEKnrmb", rd="tTwUiQlARDIX", wr="OoaP", ex="e"),
         _ltable("quiet verbose no-verbose server-response spider timestamping continue "
                 "no-clobber recursive mirror page-requisites convert-links adjust-extension "
                 "no-check-certificate no-parent no-directories force-directories "
                 "no-host-directories content-disposition https-only inet4-only inet6-only "
                 "background " + _COMMON_LONG,
                 ex="execute config",
                 rd="tries timeout wait user-agent input-file quota level accept reject "
                 "domains header user password post-data post-file method body-data limit-rate "
                 "referer max-redirect load-cookies",
                 wr="output-document output-file append-output directory-prefix save-cookies "
                 "warc-file rejected-log"))
_TAR = (_table("crutxdAvzjJZapPkmOShWlBiMUw", rd="fCTXbNHKVL", wr="g", ex="FI"),
        _ltable("create append update catenate concatenate list diff compare delete verbose "
                "gzip gunzip bzip2 xz zstd lzip lzma auto-compress preserve-permissions "
                "same-permissions absolute-names keep-old-files touch no-same-owner to-stdout "
                "sparse dereference verify check-links ignore-zeros multi-volume no-recursion "
                "recursion wildcards no-wildcards anchored no-anchored totals numeric-owner "
                "no-xattrs xattrs acls selinux one-file-system null exclude-vcs "
                "exclude-vcs-ignores sort " + _COMMON_LONG,
                rd="file directory files-from exclude exclude-from newer newer-mtime format "
                "starting-file label tape-length owner group mode mtime transform xform "
                "strip-components blocking-factor exclude-tag",
                wr="listed-incremental index-file volno-file",
                ex="extract get info-script new-volume-script to-command use-compress-program "
                "checkpoint-action rmt-command rsh-command"))
_COMPRESS = (_table("cdfhklLnNqrtvVe0123456789", rd="STMFCDB", wr="o"),
             _ltable("stdout to-stdout decompress uncompress force keep list license no-name "
                     "name quiet recursive test verbose best fast rm rsyncable extreme ultra "
                     "no-progress " + _COMMON_LONG,
                     rd="suffix threads memlimit format check", ord="long", wr="output"))
_SED = (_table("nErsuz", rd="el", ex="f", ord="i"),
        _ltable("quiet silent posix debug sandbox regexp-extended separate unbuffered "
                "null-data follow-symlinks " + _COMMON_LONG,
                ord="in-place", rd="expression line-length", ex="file"))
_PATCH = (_table("bceEflnNstTuvZmR", rd="pFgiDdBYzVx", wr="or"),
          _ltable("backup context ed remove-empty-files force ignore-whitespace normal forward "
                  "quiet silent batch set-time unified version reverse merge binary set-utc "
                  "backup-if-mismatch no-backup-if-mismatch dry-run posix verbose "
                  "follow-symlinks " + _COMMON_LONG,
                  rd="prefix strip fuzz get input ifdef directory basename-prefix "
                     "suffix version-control debug quoting-style reject-format read-only",
                  wr="output reject-file", ord="merge"))


def _patch_opts(args: list) -> tuple:
    """Patch's real getopt contract: input/directory plus any output/reject destinations."""
    extra, pos, seen, values = _parse_opts(args, *_PATCH)
    if pos:
        raise _OpaqueWriter("positional patch operands are not modelled")
    if seen & {"-B", "--prefix", "--backup-prefix", "-Y", "--basename-prefix"}:
        raise _OpaqueWriter("backup prefix")  # backup names outside the diff cannot be enumerated conservatively

    dirs = values.get("-d", []) + values.get("--directory", [])
    ins = values.get("-i", []) + values.get("--input", [])
    if len(dirs) > 1 or len(ins) > 1:
        raise _OpaqueWriter("repeated input/directory")  # repeated destination options have no single reviewable meaning

    return ins[0] if ins else None, dirs[0] if dirs else None, extra


_AWK = (_table("bcPrSOMntVhC", rd="Fve", ex="fEil", owr="dpo", ord="DL"),
        _ltable("characters-as-bytes traditional posix re-interval sandbox optimize "
                "no-optimize use-lc-numeric bignum non-decimal-data copyright gen-pot csv "
                + _COMMON_LONG,
                rd="field-separator assign source", ex="file exec include load",
                owr="dump-variables profile pretty-print", ord="debug lint"))
_COMPRESSORS = frozenset({"gzip", "gunzip", "bzip2", "bunzip2", "xz", "unxz", "lzma", "unlzma",
                          "zstd", "unzstd", "lz4", "compress", "uncompress", "pigz"})

#: sed: a `w`/`W` command, or the `w` flag of `s///`, names a file the script WRITES.
_SED_WRITE = re.compile(r"(?:^|[;{}\n]|\d|\$|/)\s*[wW]\s*\S|s(.).*?\1.*?\1[gpiImMeE0-9]*w")
#: awk: output redirection inside print/printf, a command piped into getline, or system().
#: A bare `>` elsewhere is a comparison (`NR>5`) and does not write.
_AWK_WRITE = re.compile(r"\bprintf?\b[^;{}]*?(?:>|\|)|\|\s*getline|\bsystem\s*\(")
#: Verbs that only read or print, safe to run from xargs / find -exec on governed paths.
#: (rg is NOT here: `--pre CMD` runs a program on every input -- Codex, #1349. Each verb kept has
#: no option that executes or writes, so its arguments cannot add an effect.)
_PASSIVE_VERBS = frozenset({"grep", "egrep", "fgrep", "cat", "head", "tail", "wc", "ls",
                            "stat", "sha256sum", "sha1sum", "md5sum", "b2sum", "cksum",
                            "echo", "printf", "basename", "dirname", "realpath", "readlink",
                            "du", "test", "[", "true", "diff", "cmp"})
#: find primaries: name -> (arity, kind). kind None = read; "w" = writes its first argument.
_FIND_PRIMARIES = dict(
    [(p, (0, None)) for p in (
        "-print -print0 -ls -prune -quit -true -false -depth -mount -xdev -follow -empty "
        "-readable -writable -executable -nouser -nogroup -daystart -noleaf -not -a -and -o "
        "-or ! ( ) , -ignore_readdir_race -noignore_readdir_race").split()]
    + [(p, (1, None)) for p in (
        "-name -iname -path -ipath -wholename -iwholename -lname -ilname -regex -iregex "
        "-regextype -type -xtype -maxdepth -mindepth -mtime -atime -ctime -mmin -amin -cmin "
        "-newer -anewer -cnewer -size -perm -user -group -uid -gid -links -inum -samefile "
        "-used -printf -fstype -context -files0-from").split()]
    + [(p, (1, "w")) for p in "-fprint -fprint0 -fls".split()]
    + [("-fprintf", (2, "w"))])


#: Directories whose files are taken to be what their names say. A passive name anywhere else
#: (`./cat`, `/tmp/x/cat`) is an arbitrary program that happens to share the name.
_TRUSTED_BIN_DIRS = frozenset({"/bin", "/usr/bin"})
#: `PATH` as a word anywhere in a command: an assignment, `export`, `read PATH`, `printf -v PATH`.
#: find and xargs exec their command through PATH, so a bare name is trusted only when nothing
#: in the command line can have changed it. Over-broad on purpose (`echo $PATH` counts): the
#: cost is a refused find/xargs, never a misread one.
_PATH_WORD = re.compile(r"(?<![A-Za-z0-9_])PATH(?![A-Za-z0-9_])")


def _inner_is_passive(words: list, path_pinned: bool = False) -> bool:
    """For xargs / find -exec: is the command they run one that only reads?

    Identity, not basename (Nova, #1356 P1). The old test kept `os.path.basename(words[0])`, so
    `find . -exec ./cat {} +` or `xargs /tmp/x/cat` -- any program NAMED like a passive verb --
    read as passive while it could write anything. Now the program must be either a bare
    passive name, looked up through a PATH this command line cannot have changed
    (`path_pinned`, computed by _bash_write_targets over the whole line), or a passive name
    directly inside /bin or /usr/bin. Every other spelling fails closed. An `env` that sets PATH
    or takes options is a wrapper that changes how the name is found, so it fails closed too.
    Default False: a caller that cannot vouch for PATH gets the refusal, not the trust.

    The wrappers in front of the program get the same identity rule (codex / claude-code /
    kimi-code, #1356 v3): _strip_wrappers matches a wrapper by basename, so `./env cat` or
    `/tmp/x/nice cat` stripped an arbitrary program as if it were env or nice."""
    words = list(words)
    stripped = _strip_wrappers(words)
    if not stripped:
        return False
    prefix = words[:len(words) - len(stripped)]
    if any(_PATH_WORD.search(w) or w.startswith("-") for w in prefix):
        return False
    prev = ""
    for w in prefix:
        if _ASSIGN_RE.match(w):
            continue
        if prev == "timeout" and re.match(r"^\d", w):
            prev = ""
            continue  # the duration, not a program
        if not _is_trusted_program(w, path_pinned):
            return False
        prev = os.path.basename(w)
    prog = stripped[0]
    if os.path.basename(prog) not in _PASSIVE_VERBS:
        return False
    return _is_trusted_program(prog, path_pinned)


def _is_trusted_program(prog: str, path_pinned: bool) -> bool:
    """Is `prog` the program its name says? A bare name is, when PATH is pinned; a path is only
    when it sits directly in a trusted bin directory (normalized, so `/bin/../tmp/x` is not)."""
    if "/" not in prog:
        return path_pinned
    return os.path.isabs(prog) and os.path.normpath(os.path.dirname(prog)) in _TRUSTED_BIN_DIRS


def _find_exec_open(cur: list) -> bool:
    """Is `cur` a find command with an -exec/-execdir/-ok/-okdir not yet terminated?"""
    words = _strip_wrappers(cur) if cur else []
    if not words or os.path.basename(words[0]) != "find":
        return False
    open_ = False
    for w in words[1:]:
        if w in ("-exec", "-execdir", "-ok", "-okdir"):
            open_ = True
        elif open_ and w in (";", "+"):
            open_ = False
    return open_


def _expand_old_tar(args: list) -> list:
    """`tar czf A x` -> `-c -z -f A x`: an undashed first word is a letter cluster whose
    value letters take the following words in order."""
    if not args or args[0].startswith("-") or not re.fullmatch(r"[A-Za-z]+", args[0]):
        return args
    out, k = [], 1
    for ch in args[0]:
        out.append("-" + ch)
        if _TAR[0].get(ch) in (_RD, _WR):
            if k >= len(args):
                raise _OutOfGrammar()
            out.append(args[k])
            k += 1
    return out + args[k:]


def _find_write_targets(args: list, path_pinned: bool = False) -> list:
    i = 0
    while i < len(args) and args[i] in ("-H", "-L", "-P"):
        i += 1
    while i < len(args) and args[i] in ("-D", "-O") or (i < len(args) and args[i].startswith("-O")):
        i += 2 if args[i] in ("-D", "-O") else 1
    starts = []
    while i < len(args) and not (args[i].startswith("-") or args[i] in ("!", "(", ")", ",")):
        starts.append(args[i])
        i += 1
    out = []
    while i < len(args):
        p = args[i]
        if p in ("-exec", "-execdir", "-ok", "-okdir"):
            # The terminator is `+` or `;`. The walker keeps an escaped `\;` inside this simple
            # command (see _bash_write_targets); none at all means the shell would reject it.
            end = next((k for k in range(i + 1, len(args)) if args[k] in (";", "+")), len(args))
            if not _inner_is_passive(args[i + 1:end], path_pinned):
                raise _OutOfGrammar()  # runs a command that may write
            i = end + 1
            continue
        if p == "-delete":
            out.extend(starts or ["."])
            i += 1
            continue
        if p.startswith("-newer") and len(p) == 8:  # -newerXY ref
            i += 2
            continue
        spec = _FIND_PRIMARIES.get(p)
        if spec is None:
            raise _OutOfGrammar()  # an unknown primary may act
        arity, kind = spec
        if kind == "w" and i + 1 < len(args):
            out.append(args[i + 1])
        i += 1 + arity
    return out


def _output_verb_write_targets(name: str, args: list, path_pinned: bool = False):
    """Write targets for the #1348 verbs, or None when `name` is not one of them."""
    if name == "sort":
        return _parse_opts(args, *_SORT)[0]
    if name == "uniq":
        w, pos, _, _ = _parse_opts(args, *_UNIQ)
        return w + pos[1:2]
    if name == "split":
        w, pos, _, _ = _parse_opts(args, *_SPLIT)
        return w + (pos[1:2] if len(pos) > 1 else ["."])   # default prefix `x` in the cwd
    if name == "csplit":
        w, pos, seen, _ = _parse_opts(args, *_CSPLIT)
        return w if ("-f" in seen or "--prefix" in seen) else w + ["."]  # default `xx` in cwd
    if name in ("mkdir", "mkfifo", "mknod"):
        pos = _positionals(args, opts_with_value=("-m", "--mode", "-Z", "--context"))
        return pos[:1] if name == "mknod" else pos
    if name == "curl":
        w, _, seen, vals = _parse_opts(args, *_CURL)
        # --write-out is a small program: `%output{F}` / `%output{>>F}` open F for writing, and
        # `@F` reads the program from a file this classifier does not read (Codex, #1349).
        for fmt in vals.get("-w", []) + vals.get("--write-out", []):
            if fmt.startswith("@") or "%output{" in fmt or "%{output" in fmt:
                raise _OutOfGrammar()
        w = [v for v in w if v != "-"]
        if seen & {"-O", "--remote-name", "--remote-name-all"}:
            w += vals.get("--output-dir", []) or ["."]       # named by the URL, in the cwd
        return w
    if name == "wget":
        w, _, seen, _ = _parse_opts(args, *_WGET)
        w = [v for v in w if v != "-"]
        if not seen & {"--spider", "-O", "--output-document"} and "-P" not in seen \
                and "--directory-prefix" not in seen:
            w.append(".")                                    # named by the URL, in the cwd
        return w
    if name in ("tar", "bsdtar", "gtar"):
        w, _, seen, vals = _parse_opts(_expand_old_tar(args), *_TAR)
        if "-x" in seen:
            raise _OutOfGrammar()  # extraction writes the archive's members wherever they say
        modifying = seen & {"-c", "-r", "-u", "-A", "--create", "--append", "--update",
                            "--catenate", "--concatenate", "--delete"}
        if modifying:
            w += vals.get("-f", []) + vals.get("--file", [])
        return [v for v in w if v and v != "-"]
    if name in _COMPRESSORS:
        w, pos, seen, _ = _parse_opts(args, *_COMPRESS)
        to_stdout = seen & {"-c", "--stdout", "--to-stdout", "-t", "--test", "-l", "--list"}
        if to_stdout and "--rm" not in seen:
            return w
        # The input is replaced, or (-k) a sibling output is created beside it.
        return w + pos
    if name == "find":
        return _find_write_targets(args, path_pinned)
    if name == "xargs":
        inner = _positionals(args, opts_with_value=(
            "-I", "-i", "-n", "-L", "-l", "-P", "-d", "-E", "-e", "-s", "-a", "--arg-file",
            "--delimiter", "--max-args", "--max-lines", "--max-procs", "--replace", "--eof",
            "--max-chars"))
        first = next((k for k, a in enumerate(args) if inner and a == inner[0]), None)
        if first is None or not _inner_is_passive(args[first:], path_pinned):
            raise _OutOfGrammar()  # runs a command that may write
        return []
    if name in ("awk", "gawk", "mawk", "nawk"):
        w, pos, seen, vals = _parse_opts(args, *_AWK)
        progs = vals.get("-e", []) + vals.get("--source", [])
        if not progs:
            progs = pos[:1]
        if any(_AWK_WRITE.search(p) for p in progs):
            raise _OutOfGrammar()
        # Each of -d / -p / -o given WITHOUT a file writes its default (awkvars.out /
        # awkprof.out) in the cwd -- per option: an explicit file for one does not stand in for
        # another given bare (`gawk -d -p/tmp/prof` still writes ./awkvars.out; Codex, #1349).
        for short_k, long_k in (("-d", "--dump-variables"), ("-p", "--profile"),
                                ("-o", "--pretty-print")):
            for k in (short_k, long_k):
                # Any BARE occurrence writes the default, even if another occurrence names a
                # file. (gawk honours that for -p/-o; for -d the last one wins, so counting a
                # bare -d errs toward refusing -- the safe direction.)
                if None in vals.get(k, []):
                    w.append(".")
        # An EMPTY `--dump-variables=` also writes the default awkvars.out in the cwd (gawk
        # treats it as no file given). Not so for `--profile=` / `--pretty-print=`, which
        # create nothing and print to stderr (Codex's probes, #1349 round 7).
        if "" in vals.get("--dump-variables", []):
            w.append(".")
        return [x for x in w if x != ""]
    if name in ("perl", "ruby"):
        if any(a.startswith("-") and not a.startswith("--")
               and re.match(r"^-[A-Za-z]*i", a) is not None for a in args):
            raise _OutOfGrammar()  # rewrites every file operand; the script is opaque
        return []
    return None


# One literal word: plain path characters only (#1583). A lone cp/install/rsync/ln positional made of
# anything else (a glob, a brace, `$`, a backtick, zsh's `<n-m>`) can expand to source AND destination.
_PLAIN_WORD = re.compile(r"[A-Za-z0-9_./~+@%,:= -]+")


def _last_positional_dest(pos: list) -> list:
    """The destination of a `SRC... DEST` command: the last positional, when there are two or more.
    A single positional names no destination only if it is one literal word. `cp G/x{.py,_test.py}`,
    `cp G/x*`, `cp $X`, `set -- A B; cp "$@"` and `ln -f G/x*` all run as `CMD SRC DEST`, and DEST
    may be a closure file, so a non-literal lone word is out of grammar: a write iff closure
    vocabulary appears in the line (#1583). The test is inverted (allow plain, refuse the rest) so
    no expansion form, in bash or zsh, needs listing. A same-line comment becomes positionals too;
    then only the union is safe, because the comment's last word must not hide a governed source."""
    if any(isinstance(p, str) and _AMBIGUOUS_LITERAL in p for p in pos):
        raise _OpaqueWriter("literal-expansion")
    if any(isinstance(p, str) and p.startswith("#") for p in pos):
        return pos
    if len(pos) == 1 and not _PLAIN_WORD.fullmatch(pos[0]):
        raise _OutOfGrammar()
    return [pos[-1]] if len(pos) >= 2 else []


def _command_write_targets(words: list, stdin_src=None, path_pinned: bool = False,
                           cwd=None) -> list:
    """Write-position arguments of ONE simple command. Unknown commands contribute NONE —
    their file args are read positions by default (the anti-FP stance; the daemon's
    destructive preset stays behind anything exotic)."""
    words = _strip_wrappers(words)
    if not words:
        return []
    name = os.path.basename(words[0])
    args = words[1:]

    if name == "enable":
        # Loading or disabling builtins changes what later names execute.
        raise _OutOfGrammar()

    if name == "shopt":
        if any(_has_subst(arg) for arg in args):
            raise _OutOfGrammar()
        if "allexport" in args:
            set_opt = any(a == "-s" or (a.startswith("-") and not a.startswith("--")
                                      and "s" in a[1:]) for a in args)
            unset = any(a == "-u" or (a.startswith("-") and not a.startswith("--")
                                     and "u" in a[1:]) for a in args)
            query = any(a in ("-q", "-p") or (a.startswith("-") and not a.startswith("--")
                                             and ("q" in a[1:] or "p" in a[1:])) for a in args)
            if set_opt or (not unset and not query):
                raise _OutOfGrammar()
        return []

    if name == "set":
        # allexport makes every later bare assignment a child-environment mutation.
        for i, arg in enumerate(args):
            if _has_subst(arg):
                raise _OutOfGrammar()
            if arg == "--":
                break
            if arg == "-o" and i + 1 < len(args) and args[i + 1] == "allexport":
                raise _OutOfGrammar()
            if (arg.startswith("-") and not arg.startswith("--")
                    and "a" in arg[1:]):
                raise _OutOfGrammar()
        return []

    if name in ("export", "readonly", "declare", "typeset", "local"):
        # An unsafe variable exported here reaches a LATER simple command, which the
        # per-command prefix check cannot see. Declaration flags do not make the name inert:
        # declare -x LD_PRELOAD=... is the same execution path as export LD_PRELOAD=....
        for arg in args:
            var = re.split(r"\+?=", arg, maxsplit=1)[0]
            if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", var) and not _safe_env_assignment(var):
                raise _OutOfGrammar()
        return []

    if name in ("cp", "mv", "install", "rsync"):
        ovals = ("-t", "--target-directory", "-S", "--suffix", "-m", "-o", "-g",
                 "--mode", "--owner", "--group", "--backup")
        tdir = _opt_value(args, "-t", "--target-directory")
        pos = _positionals(args, opts_with_value=ovals)
        if name == "mv":
            # mv is rm+cp: the SOURCE is destroyed too, so every operand is a write
            # position (mv <gatefile> /tmp/ disarms the gate as surely as rm does).
            return pos + ([tdir] if tdir else [])
        if tdir:
            return [tdir]
        return _last_positional_dest(pos)
    if name == "tee":
        return _positionals(args)
    if name == "dd":
        return [a[3:] for a in args if a.startswith("of=")]
    if name == "patch":
        # -d changes where patch reads -i and where its targets land. The shell has already
        # opened a `<` source, so stdin stays with the shell's cwd instead.
        try:
            pin, directory, extra = _patch_opts(args)
        except _OutOfGrammar:
            raise _OpaqueWriter("patch options outside the modelled grammar")
        patch_cwd = _join_eff(cwd or "", directory) if directory else cwd
        source_cwd = patch_cwd if pin is not None else cwd
        pin = pin or stdin_src
        if not pin:
            raise _OpaqueWriter()
        targets = _patch_write_targets(pin, cwd=source_cwd) + [w for w in extra if w != "-"]
        if directory:
            targets = [os.path.abspath(os.path.expanduser(_join_eff(patch_cwd, t)))
                       for t in targets]
        return targets
    if name == "sed":
        # #1348: parsed against sed's option table (any spelling of -e/-f/-i), and a script
        # with a `w`/`W` command or `s///w` is out of grammar: it names a file to write.
        _, pos, seen, vals = _parse_opts(args, *_SED)
        scripts = vals.get("-e", []) + vals.get("--expression", [])
        operands = pos if scripts else pos[1:]
        bsd_suffix = (not scripts and not vals.get("-f") and not vals.get("--file")
                      and vals.get("-i") and all(v is None for v in vals["-i"])
                      and "--in-place" not in seen and len(pos) >= 3
                      and (pos[0] == "" or pos[0].startswith(".")))
        if bsd_suffix:
            # BSD sed (macOS): a BARE `-i` takes the backup suffix as the NEXT argument
            # (`sed -i '' SCRIPT FILE`, `sed -i .bak SCRIPT FILE`), so the script is the second
            # positional, not an operand (#1598: a script naming a closure path was refused as a
            # closure write). Taken only on this shape: as a GNU script, `''` edits nothing and a
            # dot-led one is a syntax error, so no GNU act that writes content reads this way.
            scripts, operands = pos[1:2], pos[2:]
        if not scripts:
            scripts = pos[:1]
        if any(_SED_WRITE.search(sc) for sc in scripts):
            raise _OutOfGrammar()
        if seen & {"-i", "--in-place"}:
            return operands
        return []
    if name in ("chmod", "chown", "chgrp"):
        pos = _positionals(args, opts_with_value=("--reference",))
        return pos[1:]
    if name == "truncate":
        return _positionals(args, opts_with_value=("-s", "--size", "-r", "--reference"))
    if name == "ln":
        pos = _positionals(args, opts_with_value=("-t", "--target-directory", "-S", "--suffix"))
        tdir = _opt_value(args, "-t", "--target-directory")
        if tdir:
            return [tdir]
        return _last_positional_dest(pos)
    if name in ("rm", "unlink", "rmdir", "shred"):
        return _positionals(args)
    if name == "touch":
        return _positionals(args, opts_with_value=("-d", "-t", "-r", "--date", "--reference"))
    if re.fullmatch(r"python[\d.]*|perl[\d.]*|node|ruby[\d.]*", name):
        # Direct script ARGV is a WRITE floor. Leading options do not disarm it: skip only
        # modeled script-preserving options. Inline code/module/stdin forms keep their existing
        # deferred behavior; output-changing and unknown options stay out of grammar.
        family = re.match(r"[a-z]+", name).group()
        no_value = {
            "python": {"-b", "-bb", "-B", "-d", "-E", "-i", "-I", "-O", "-OO",
                       "-P", "-q", "-s", "-S", "-u", "-v", "-x"},
            "node": {"--no-warnings"},
            "perl": {"-n", "-p"},
            "ruby": set(),
        }[family]
        with_value = {"python": {"-W", "-X", "--check-hash-based-pycs"}}.get(family, set())
        inline = {
            "python": ("-c", "-m"),
            "node": ("-e", "--eval", "-p", "--print"),
            "perl": (),
            "ruby": ("-e",),
        }[family]
        i = 0
        while i < len(args):
            arg = args[i]
            if arg == "--":
                i += 1
                break
            if not arg.startswith("-"):
                break
            if arg == "-" or any(arg.startswith(opt) for opt in inline):
                return []
            if family == "perl" and re.match(r"-[np]*[eE]", arg):
                return []
            if arg in no_value:
                i += 1
                continue
            if arg in with_value:
                i += 2
                continue
            if any(arg.startswith(opt) and len(arg) > len(opt) for opt in with_value):
                i += 1
                continue
            raise _OutOfGrammar()
        if i >= len(args):
            return []
        if args[i] == "-":
            return []
        return [a.split("=", 1)[1] if a.startswith("--") and "=" in a and a.split("=", 1)[1]
                else a for a in args[i + 1:]]
    verb_out = _output_verb_write_targets(name, args, path_pinned)
    if verb_out is not None:
        return verb_out
    if name == "git":
        # Skip global options to find the subcommand. Each -C changes where a patch source is
        # read AND where its targets land; successive relative -C values compose.
        i = 0
        git_cwd = None
        while i < len(args):
            a = args[i]
            if a == "-C":
                if i + 1 < len(args):
                    git_cwd = _join_eff(git_cwd or cwd or "", args[i + 1])
                i += 2
                continue
            if a in ("-c", "--git-dir", "--work-tree", "--namespace"):
                i += 2
                continue
            if a.startswith("-"):
                i += 1
                continue
            break
        if i >= len(args):
            return []
        sub, rest = args[i], args[i + 1:]
        if sub in ("apply", "am"):
            if sub == "apply":
                # --stat/--numstat/--summary/--check never write: they inspect the patch and
                # turn apply mode OFF, so the patch content is not a write set at all, and an
                # unreadable or variable-hidden path is NOT opaque — there is nothing to be
                # opaque about. kimi's 09-29 findings (#1175): this cell — a read-only apply
                # with the patch behind a shell variable — was 5 of 13 withdrawals in one
                # reviewed morning, and every asker absorbed the cost instead of the grammar
                # learning. Only `--apply` re-arms the write; with it present the full
                # content analysis stands. (--cached/--index select WHERE an apply would
                # write; with a read-only flag there is no apply.)
                if any(f in rest for f in ("--stat", "--numstat", "--summary", "--check")) \
                        and "--apply" not in rest:
                    return []
            # The write set lives inside the named patch/mbox files (or stdin). Resolve by
            # reading them; unreadable/unknowable -> _OpaqueWriter -> unconditional fail-close.
            pfiles = [a for a in rest if not a.startswith("-")]
            from_stdin = False
            if not pfiles and stdin_src:
                pfiles = [stdin_src]
                from_stdin = True
            if not pfiles:
                raise _OpaqueWriter()
            out, resolved = [], False
            for pf in pfiles:
                try:
                    # The shell opens `< patch` before git starts, so stdin belongs to the
                    # shell's cwd, not -C. A positional patch is git's own operand and does.
                    source_cwd = cwd if from_stdin else git_cwd or cwd
                    targets = _patch_write_targets(pf, cwd=source_cwd)
                    if git_cwd:
                        targets = [os.path.abspath(os.path.expanduser(_join_eff(git_cwd, t)))
                                   for t in targets]
                    out.extend(targets)
                except _OpaqueWriter:
                    # A BARE DIGIT THAT CANNOT BE OPENED IS A FILE DESCRIPTOR, not a patch
                    # file. `_tokenize` runs shlex with `punctuation_chars`, which splits
                    # `2>&1` into `2`, `>&`, `1` and keeps NO adjacency — so the fd lands in
                    # the simple command's word list exactly like an argument, and this
                    # branch collected it as a second patch file. `_patch_write_targets`
                    # then failed to open it and raised _OpaqueWriter("2"): an UNCONDITIONAL
                    # fail-close naming a file descriptor as the governance resource, on a
                    # command whose real patch had already been read and named nothing in
                    # the closure. Measured on CBP 2026-08-18 and appealed (a3534df3),
                    # upheld cross-vendor by kimi-code, which reproduced it byte-exact.
                    #
                    # The skip is deliberately conditioned on the READ FAILING, not on the
                    # shape alone: a patch file that really is named `2` still opens, still
                    # parses, and still contributes its targets. Dropping every bare digit
                    # unread would have opened a hole exactly the width of `git apply 2`.
                    #
                    # The `>&` branch in `_bash_write_targets` already skips the RIGHT side
                    # of the same operator (`nxt.isdigit()` after a punct containing `&`).
                    # It ran one token too late to catch the left side; this is that shape,
                    # caught where the damage was.
                    if pf.isdigit():
                        continue
                    raise
                resolved = True
            if not resolved:
                # Every operand was an fd, so no patch source was named at all — the content
                # is arriving on a pipe this classifier cannot read. Same posture as the
                # `not pfiles` case above, and the same reason.
                raise _OpaqueWriter()
            return out
        if sub == "reset":
            # #798: a hard reset can erase every uncommitted approved write in a shared
            # worktree without naming any targets. Git accepts unambiguous long-option
            # abbreviations, but only before the `--` that starts pathspec operands.
            options_end = rest.index("--") if "--" in rest else len(rest)
            for arg in rest[:options_end]:
                if arg.startswith("--") and len(arg) > 2 and "hard".startswith(arg[2:]):
                    raise _OpaqueWriter("git reset --hard")
            return []
        if sub == "checkout":
            # Only explicit pathspec overwrite (`checkout [-|tree-ish] -- paths`); a branch
            # switch is not a targeted closure write.
            if "--" in rest:
                return rest[rest.index("--") + 1:]
            return []
        if sub in ("rm", "mv"):
            options_end = rest.index("--") if "--" in rest else len(rest)
            if "--dry-run" in rest[:options_end] or "-n" in rest[:options_end]:
                return []
            if sub == "rm" and any(
                    a == "--pathspec-from-file" or a.startswith("--pathspec-from-file=")
                    for a in rest[:options_end]):
                raise _OpaqueWriter()
            return _positionals(rest)
        if sub == "restore":
            return _positionals(rest, opts_with_value=("-s", "--source"))
        if sub == "clean":
            return _positionals(rest)
        # #1348: any subcommand writes through `--output[=F]` / `--output-directory`, and git's
        # parser accepts unique abbreviations (`--out=F`); plus `-o` where it means output.
        out = []
        for k, a in enumerate(rest):
            if a.startswith("--out"):
                nm, eq, val = a[2:].partition("=")
                if "output".startswith(nm) or "output-directory".startswith(nm):
                    if not eq and k + 1 < len(rest):
                        val = rest[k + 1]
                    if val:
                        out.append(val)
        if sub in ("format-patch", "archive", "bundle"):
            out += [rest[k + 1] for k, a in enumerate(rest[:-1]) if a == "-o"]
            out += [a[2:] for a in rest if a.startswith("-o") and len(a) > 2
                    and not a.startswith("--")]
        if sub == "bundle" and rest[:1] == ["create"] and len(rest) > 1:
            out.append(rest[1])
        return out
    return []


def _future_link_target(eff, cwd, target, links):
    compare_base = eff if (os.path.isabs(eff) or eff.startswith("~")) else \
        (os.path.normpath(os.path.join(cwd or "", eff)) if cwd and eff else (eff or cwd or ""))
    for index in range(len(links) - 1, -1, -1):
        dest, src, link_base, symbolic = links[index]
        dest_path = os.path.expanduser(_join_eff(link_base, dest))
        root = (os.path.normpath(os.path.join(
            os.path.realpath(os.path.dirname(dest_path)), os.path.basename(dest_path)))
            if symbolic else os.path.realpath(dest_path))
        candidate_path = os.path.expanduser(_join_eff(compare_base, target))
        lexical = os.path.normpath(os.path.abspath(candidate_path))
        suffix = None
        if symbolic:
            prefix = lexical
            while True:
                resolved = os.path.normpath(os.path.join(
                    os.path.realpath(os.path.dirname(prefix)), os.path.basename(prefix)))
                if resolved == root:
                    suffix = lexical[len(prefix):].lstrip(os.sep)
                    break
                parent = os.path.dirname(prefix)
                if parent == prefix:
                    break
                prefix = parent
        if suffix is None:
            candidate = os.path.realpath(candidate_path)
            if candidate != root and not candidate.startswith(root.rstrip(os.sep) + os.sep):
                continue
            suffix = candidate[len(root):].lstrip(os.sep)
        source_base = os.path.dirname(root) if symbolic else link_base
        source = (os.path.realpath(os.path.expanduser(_join_eff(source_base, src))) if symbolic
                  else os.path.abspath(os.path.expanduser(_join_eff(source_base, src))))
        mapped = os.path.normpath(os.path.join(source, suffix)) if suffix else source
        # Resolve chains recursively. Dropping the link just used guarantees termination, even
        # when two destinations point at one another.
        return _future_link_target(link_base, "", mapped, links[:index])
    return _join_eff(eff, target)


def _future_link_forms(eff, cwd, target, links):
    original = _join_eff(eff, target)
    mapped = _future_link_target(eff, cwd, target, links)
    return (original,) if mapped == original else (original, mapped)


def _flush_simple_command(words: list, eff: str, targets: list, stdin_src=None,
                          path_pinned: bool = False, cwd=None, future_ln=None) -> str:
    """Resolve ONE simple command: detect out-of-grammar heads (shell block, `bash -c`,
    `eval`, `git apply`/`patch` — the last two via _command_write_targets), track `cd` into
    the effective cwd, else append this command's cd-resolved write targets. Returns the
    (possibly updated) effective cwd. Raises _OutOfGrammar on an out-of-grammar construct."""
    stripped = _strip_wrappers(words)
    if not stripped:
        return eff
    head = stripped[0]
    base = os.path.basename(head) if isinstance(head, str) else ""
    # Shell block / control-flow keyword governing this command. FP12 port (2026-09-04):
    # strip the keyword and resolve the command that FOLLOWS it — see the block comment
    # above _control_flow_remainder for why the keyword never hid a write. None (an
    # unmodelled block shape) is still out of grammar; [] (header/closer) runs nothing.
    if head in _SHELL_BLOCK_KEYWORDS or base in _SHELL_BLOCK_KEYWORDS:
        remainder = _control_flow_remainder(stripped)
        if remainder is None:
            raise _OutOfGrammar()
        if not remainder:
            return eff
        # The strip consumes what it models and hands back the rest unchanged. If what it
        # hands back STILL starts with a block keyword — `{`, `}`, `((`, `[[`, `function`,
        # `select` — the construct is unmodelled and must stay out of grammar. This check is
        # load-bearing here and not in the classifier: an unknown head REFUSES there (it is
        # absent from the read-only allowlist) but contributes NO write targets here (the
        # anti-FP default), so without it `{ cp x GATE; }` resolved to nothing and was
        # permitted. Caught by test_control_flow_read_is_read_fp12's write arm before it
        # shipped, 2026-09-04.
        if remainder[0] in _SHELL_BLOCK_KEYWORDS:
            raise _OutOfGrammar()
        words = stripped = remainder
        head = stripped[0]
        base = os.path.basename(head) if isinstance(head, str) else ""
    # `bash -c` / `sh -c` / `eval` -> opaque program string -> out of grammar.
    if base == "eval":
        raise _OutOfGrammar()
    if base in _SUBSHELL_CMDS and any(a == "-c" for a in stripped[1:]):
        raise _OutOfGrammar()
    # `cd <literal dir>` -> adjust the effective cwd for subsequent relative write targets.
    if base == "cd":
        rest = [a for a in stripped[1:] if not a.startswith("-")]
        if rest:
            d = rest[0]
            if _has_subst(d):
                return eff  # a computed cd cannot be tracked; leave eff unchanged
            eff = d if (os.path.isabs(d) or d.startswith("~")) \
                else os.path.normpath(os.path.join(eff or ".", d))
        return eff
    # Content-borne writers (patch -d, git apply) read their input relative to the
    # EFFECTIVE directory: the event cwd composed with any cd so far. Targets keep their
    # relative spelling (joined with eff only), so a relative target still carries its
    # cwd-joined form downstream (claim_self_write, write_verdicts).
    run_dir = eff if (os.path.isabs(eff) or eff.startswith("~")) else \
        (os.path.normpath(os.path.join(cwd, eff)) if cwd and eff else (eff or cwd))
    for tg in _command_write_targets(words, stdin_src, path_pinned, cwd=run_dir):  # may raise
        if _AMBIGUOUS_LITERAL in tg or _AMBIGUOUS_LITERAL in eff:
            raise _OpaqueWriter("literal-expansion")
        if _has_subst(tg):
            raise _OutOfGrammar()  # substitution in a write position
        targets.extend(_future_link_forms(eff, cwd, tg, future_ln or []))
    if base == "ln" and future_ln is not None:
        link_cwd = eff if (os.path.isabs(eff) or eff.startswith("~")) else \
            (os.path.normpath(os.path.join(cwd or "", eff)) if cwd and eff else (eff or cwd or ""))
        args = stripped[1:]
        pos = _positionals(args, opts_with_value=("-t", "--target-directory", "-S", "--suffix"))
        tdir = _opt_value(args, "-t", "--target-directory")
        sources = pos if tdir else (pos[:-1] or pos)
        short_options = [a[1:] for a in args if a.startswith("-") and not a.startswith("--")]
        no_target_directory = any(
            a.startswith("--") and len(a) >= 5 and "no-target-directory".startswith(a[2:])
            for a in args) or any("T" in a for a in short_options)
        no_dereference = any(
            a.startswith("--") and len(a) >= 5 and "no-dereference".startswith(a[2:])
            for a in args) or any("n" in a for a in short_options)
        if tdir:
            destinations = [os.path.join(tdir, os.path.basename(src)) for src in sources]
        elif len(pos) == 1:
            destinations = [os.path.basename(pos[0])]
        elif len(pos) == 2:
            candidate = pos[-1]
            resolved = os.path.expanduser(_join_eff(link_cwd, candidate))
            descend = (os.path.isdir(resolved) and not no_target_directory
                       and not (no_dereference and os.path.islink(resolved)))
            destinations = ([os.path.join(candidate, os.path.basename(pos[0]))]
                            if descend else [candidate])
        else:
            destinations = [os.path.join(pos[-1], os.path.basename(src)) for src in sources]
        symbolic = any(a == "--symbolic" or (a.startswith("-") and not a.startswith("--")
                       and "s" in a[1:]) for a in args)
        for src, dest in zip(sources, destinations):
            if _has_subst(src) or _has_subst(dest):
                raise _OutOfGrammar()
            # A link created now cannot be realpath'd yet. Later targets under its destination
            # resolve to the source; unrelated later targets stay ordinary writes.
            future_ln.append((dest, src, link_cwd, symbolic))
    return eff



# `(?<!<)` as well as `(?!<)`: without it the match starts at the SECOND `<` of a `<<<`
# here-string, reads its word as a heredoc delimiter, and strips every following line as
# body — `cat <<< EOF` + newline + `echo x > <governed>` classified read (codex, 13545).
_HEREDOC_OP = re.compile(r"(?<!<)<<-?(?!<)\s*([\'\"]?)([A-Za-z_][A-Za-z0-9_]*)\1")


def _strip_heredoc_bodies(command: str) -> str:
    """Remove heredoc BODIES (a line-delimited construct) before tokenizing, keeping the
    operator line itself -- bash executes the rest of that line. Terminator match is
    deliberately loose (stripped compare): terminating early retains body lines as code
    (a false positive), never drops executable code (a bypass)."""
    lines = command.split("\n")
    out, i = [], 0
    while i < len(lines):
        line = lines[i]
        out.append(line)
        delims = [m.group(2) for m in _HEREDOC_OP.finditer(line)]
        i += 1
        for d in delims:
            while i < len(lines) and lines[i].strip() != d:
                i += 1
            if i < len(lines):
                i += 1  # consume the terminator line
    return "\n".join(out)


def _has_ansi_c_quote(command: str) -> bool:
    """Whether an UNQUOTED `$'` opens an ANSI-C quote (#485); unsure -> True.

    POSIX shlex does not model that form. In particular, an apostrophe inside it is literal to
    Bash but closes the quote to shlex, so a later write can land in a heredoc body or outside
    the command the classifier sees. Detect it at the BASE boundary and make it undecidable
    rather than return a different program as read. Ordinary quoted strings do not trigger it.

    ONE scan tracks quotes, comments and heredoc bodies together, the way Bash's lexer does, so
    a quote inside a comment or heredoc body cannot hide a later opener or manufacture one, and
    a `<<WORD` or `#` spelled inside quotes, after a backslash, or mid-word cannot open a fake
    heredoc or comment that swallows the rest. Where this scan cannot tell what Bash would do
    (an unterminated heredoc, `<<` on a line holding `((`, a comment holding a backtick), it
    answers True: out of grammar, never read.
    """
    quote, i, n, pending = None, 0, len(command), []
    while i < n:
        c = command[i]
        if c == "\\" and quote != "'":
            i += 2
            continue
        if quote is None:
            if c == "\n" and pending:
                j = i + 1
                for strip, delim, expands in pending:
                    while True:
                        k = command.find("\n", j)
                        line = command[j:] if k < 0 else command[j:k]
                        if expands and line.endswith("\\"):
                            return True  # Bash joins \<newline> in an unquoted body
                        if (line.lstrip("\t") if strip else line) == delim:
                            j = n if k < 0 else k + 1
                            break
                        if k < 0:
                            return True  # unterminated heredoc body
                        j = k + 1
                pending, i = [], j
                continue
            if c == "#" and (i == 0 or command[i - 1] in " \t\r\n;|&("):
                eol = command.find("\n", i)
                if "`" in (command[i:] if eol < 0 else command[i:eol]):
                    return True  # Bash ends a comment inside backticks at the backtick
                if eol < 0:
                    return False
                i = eol
                continue
            if c == "$":
                j = i + 1
                while j + 1 < n and command[j] == "\\" and command[j + 1] == "\n":
                    j += 2
                if j < n and command[j] == "'":
                    return True
            if c == "<" and command.startswith("<<", i) and (i == 0 or command[i - 1] != "<") \
                    and not command.startswith("<<<", i):
                m = _HEREDOC_OP.match(command, i)
                if not m or (m.end() < n and command[m.end()] not in " \t\r\n;&|<>()"):
                    return True  # a delimiter word this scan does not model (\EOF, "E F", EOF-1)
                if "((" in command[command.rfind("\n", 0, i) + 1:i]:
                    return True  # may be an arithmetic shift, not a heredoc
                pending.append((command.startswith("<<-", i), m.group(2), not m.group(1)))
                i = m.end()
                continue
        if c == "'":
            quote = None if quote == "'" else ("'" if quote is None else quote)
        elif c == '"':
            quote = None if quote == '"' else ('"' if quote is None else quote)
        i += 1
    return False


def _bash_write_targets(command: str, cwd=None) -> list:
    """Union the write targets of every bounded literal-assignment variant."""
    if _has_ansi_c_quote(command):
        raise _OutOfGrammar()
    toks = _tokenize(_strip_heredoc_bodies(command))
    path_pinned = not _PATH_WORD.search(command)
    if "'" in command:
        return _bash_write_targets_resolved(toks, path_pinned, cwd=cwd)
    values = _literal_assignment_values(toks)
    ifs_touched = any(_IFS_WORD.search(tok) for tok in toks)
    targets = []
    deferred_oog = False
    for variant in _literal_token_variants(toks, values, ifs_touched):
        try:
            targets.extend(_bash_write_targets_resolved(variant, path_pinned, cwd=cwd))
        except _OutOfGrammar as exc:
            targets.extend(exc.targets)
            deferred_oog = True
    if deferred_oog:
        raise _OutOfGrammar(targets)
    return list(dict.fromkeys(targets))


def _bash_write_targets_resolved(toks: list, path_pinned: bool, cwd=None) -> list:
    """Resolve one literal variant against redirects and the cd-tracked effective cwd."""
    targets, cur = [], []
    # An out-of-grammar SIMPLE command is remembered, not raised on the spot: the walk goes on,
    # so a later opaque writer (an unreadable `git apply` / `patch`, which refuses
    # unconditionally) still decides. Raising at the first one let `tar -x ... && git apply
    # <unreadable>` resolve to the weaker, vocabulary-conditional posture (#1348 replay).
    deferred_oog = False
    future_ln = []
    stdin_src = None  # `< file` source for the current simple command (patch input)
    eff = ""  # relative cwd accumulator; _flush_simple_command composes it with the event cwd
    # A bare name run by find -exec / xargs is found through PATH; the wrapper pins it only
    # when no word of this line (heredoc bodies included) names PATH (Nova, #1356).
    i = 0
    while i < len(toks):
        t = toks[i]
        if t == ";" and _find_exec_open(cur):
            # `find ... -exec CMD {} \;`: the tokenizer cannot tell an escaped `\;` from a
            # separator, and treating it as one ended `find` here and turned what follows
            # (`-fprint F`, `-delete`) into a "command" of its own that writes nothing (#1349
            # round 4). Keep it as find's terminator. For an unescaped `;` this over-reads
            # (bash would end the command there and fail), which errs toward refusing.
            cur.append(t)
            i += 1
            continue
        if t in _SEPARATORS:
            if cur:
                try:
                    eff = _flush_simple_command(cur, eff, targets, stdin_src, path_pinned, cwd=cwd, future_ln=future_ln)
                except _OutOfGrammar:
                    deferred_oog = True
                cur = []
            stdin_src = None
            i += 1
            continue
        if _is_punct(t):
            if (">" in t or "<" in t) and cur and cur[-1].isdigit():
                cur.pop()  # leading fd number belongs to the redirect, not to argv
            if ">" in t:
                nxt = toks[i + 1] if i + 1 < len(toks) else None
                if nxt is not None and "&" in t and nxt.isdigit():
                    i += 2  # fd dup (2>&1) — not a file
                    continue
                if nxt is not None and nxt not in _SEPARATORS and not _is_punct(nxt):
                    if _AMBIGUOUS_LITERAL in nxt or _AMBIGUOUS_LITERAL in eff:
                        raise _OpaqueWriter("literal-expansion")
                    if _has_subst(nxt):
                        raise _OutOfGrammar(targets)  # unresolved redirect (write) position
                    targets.extend(_future_link_forms(eff, cwd, nxt, future_ln))
                    i += 2
                    continue
                i += 1
                continue
            if t in ("<", "<<", "<<<", "<<-"):
                if t == "<" and i + 1 < len(toks) and not _is_punct(toks[i + 1]):
                    stdin_src = toks[i + 1]  # patch/git-apply may consume this as input
                i += 2  # read redirect / heredoc delimiter — source side, skip operand
                continue
            i += 1
            continue
        cur.append(t)
        i += 1
    if cur:
        try:
            eff = _flush_simple_command(cur, eff, targets, stdin_src, path_pinned, cwd=cwd, future_ln=future_ln)
        except _OutOfGrammar:
            deferred_oog = True
    if deferred_oog:
        raise _OutOfGrammar(targets)
    return targets


# ── Classification ──────────────────────────────────────────────────────────────────────────
_PATH_KEYS = ("file_path", "path", "notebook_path")
_BASH_TOOLS = frozenset({"Bash", "Shell"})
# Tools whose path argument is a READ position. Anything not listed here and not Bash is
# treated conservatively: its path keys are write positions (an unknown tool might mutate).
# The lower-case names are the gemini/being spellings of the same reads (the gemini shim's
# lineage map; a SAGE being's memory_read reaches the gate as `read_file` unmapped, #1342).
_READ_PATH_TOOLS = frozenset({"Read", "Glob", "Grep", "LS", "NotebookRead", "TodoWrite",
                              "TodoList", "WebFetch", "WebSearch", "GetGoal",
                              "read_file", "read_many_files", "glob", "search_file_content",
                              "list_directory", "web_fetch", "google_web_search",
                              # A being's scope ASK: its path is what it asks for, not a
                              # destination. Filing records a petition; it does not write the
                              # requested file (cbp-being, 2026-10-19).
                              "request_scope"})
# A being's COMPOSED reads (SAGE being_gate_client, #1361): the seat builds a grep / git read from
# {pattern, path}, so their `path` is the read target, never a destination. The NAME buys nothing
# else (review hold on #1362): a `command` such an event carries is classified for write positions
# exactly as a Bash command is, and file_path / notebook_path keep the unknown-tool reading.
_COMPOSED_READ_TOOLS = frozenset({"search", "git_read"})


def _write_position_targets(tool_name: str, tool_input: Any, cwd=None) -> tuple:
    """(targets, note). note is None or "unparseable" (Bash tokenizer failure: write
    positions undecidable, every raw token becomes a conservative candidate)."""
    if not isinstance(tool_input, dict):
        return [], None
    if tool_name in _READ_PATH_TOOLS:
        return [], None
    if tool_name in _COMPOSED_READ_TOOLS:
        targets, note = [], None
        if isinstance(tool_input.get("command"), str) and tool_input["command"].strip():
            targets, note = _write_position_targets("Bash", {"command": tool_input["command"]},
                                                     cwd=cwd)
        rest = [v for k in _PATH_KEYS
                if k != "path" and isinstance((v := tool_input.get(k)), str) and v]
        return list(targets) + rest, note
    if tool_name in _BASH_TOOLS:
        cmd = tool_input.get("command")
        if not isinstance(cmd, str) or not cmd.strip():
            return [], None
        try:
            return _bash_write_targets(cmd, cwd=cwd), None
        except _OpaqueWriter as ow:
            # Unreadable patch content, expansion overflow, or ambiguous IFS/glob expansion:
            # the write set is unknowable and NO vocabulary condition applies.
            return [ow.source], "opaque-writer"
        except _OutOfGrammar as exc:
            # Preserve concrete targets found in other literal variants, then add the
            # write-capable vocabulary for the variant that stayed undecidable.
            return list(exc.targets) + _vocab_tokens(cmd), "out-of-grammar"
        except Exception:
            return cmd.split(), "unparseable"
    # Write / Edit / NotebookEdit / unknown tools: the stated destination keys, and ONLY
    # those. content / old_string / new_string are payload, never destination (FP8 class;
    # this is also what makes Edit and Write classify identically).
    return [v for k in _PATH_KEYS
            if isinstance((v := tool_input.get(k)), str) and v], None


def _read_position_mentions(tool_name: str, tool_input: Any) -> list:
    """Everything the call NAMES in a non-write position. Only used to classify "read"
    (allowed + witnessed) — never to deny. Write positions were already checked; a token
    reappearing here cannot upgrade anything."""
    if not isinstance(tool_input, dict):
        return []
    out = []
    if tool_name in _BASH_TOOLS or tool_name in _COMPOSED_READ_TOOLS:
        cmd = tool_input.get("command")
        if isinstance(cmd, str) and cmd.strip():
            try:
                out.extend(t for t in _tokenize(cmd) if not _is_punct(t))
            except Exception:
                out.extend(cmd.split())
    for k in _PATH_KEYS:
        v = tool_input.get(k)
        if isinstance(v, str) and v:
            out.append(v)
    return out


def _read_position_mentions_with_cwd(tool_name: str, tool_input: Any, cwd: Optional[str]) -> list:
    """`(mention, effective_cwd)` pairs, with invocation-cwd evidence always retained.

    A shell-builtin `cd` changes the effective cwd only where its success governs the read, or
    where its target exists and is executable at classification. Only `|| exit` proves the
    preceding chain; `return` at top level and other ORs do not. Conditional `&&` chains otherwise
    end at `;` or a newline. Later statements may change cwd again, but a `cd` on the right of a
    non-exit `||` stays unproven. That reset favors provable evidence over the likely successful
    location. Extra operands and `command -v`/`-V` do not move the shell. External wrapper commands,
    redirect operands and `cd -`/computed dirs leave invocation cwd in force. A target removed or
    renamed by an earlier command remains a classification-time residual.
    """
    fallback = lambda: [(t, cwd) for t in _read_position_mentions(tool_name, tool_input)]
    if not isinstance(tool_input, dict) or tool_name not in (_BASH_TOOLS | _COMPOSED_READ_TOOLS):
        return fallback()
    cmd = tool_input.get("command")
    if not isinstance(cmd, str) or not cmd.strip() or "<<" in cmd:
        return fallback()
    try:
        toks = _tokenize(cmd)
    except Exception:
        return fallback()

    def or_exit(index):
        j = index + 1
        if j >= len(toks):
            return False
        if toks[j] != "exit":
            return False
        j += 1
        if j < len(toks) and toks[j].isdigit():
            j += 1
        return j == len(toks) or toks[j] in (";", "\n")

    out, simple = [], []
    eff, prev_sep, conditional_cd, cd_allowed = cwd or "", None, False, True
    or_proven = False

    def flush(after):
        nonlocal eff, conditional_cd, cd_allowed
        if not simple:
            return
        out.extend((w, eff) for w in simple if not _is_punct(w))
        clean, skip = [], False
        for t in simple:
            if skip:
                skip = False
                continue
            if t in ("<", ">", "<<", "<<<", ">>", "<&", ">&", "<>", ">|", "&>", "&>>"):
                if clean and clean[-1].isdigit():
                    clean.pop()
                skip = True
                continue
            if not _is_punct(t):
                clean.append(t)
        i = 0
        while i < len(clean) and _ASSIGN_RE.match(clean[i]):
            i += 1
        while i < len(clean) and clean[i] in ("command", "time", "builtin"):
            wrapper = clean[i]
            i += 1
            while i < len(clean) and clean[i].startswith("-") and clean[i] != "-":
                if wrapper == "command" and any(c in "vV" for c in clean[i].lstrip("-")):
                    return
                i += 1
        if i >= len(clean) or clean[i] != "cd":
            return
        stripped = clean[i:]
        rest = [a for a in stripped[1:] if not a.startswith("-")]
        if len(rest) > 1:
            return
        if not rest or rest[0] == "-" or _has_subst(rest[0]):
            eff, conditional_cd, cd_allowed = cwd or "", False, False
            return
        if not cd_allowed:
            return
        if prev_sep == "||" and not or_proven:
            eff, conditional_cd, cd_allowed = cwd or "", False, False
            return
        if prev_sep == "&&" and after in (";", "\n"):
            eff, conditional_cd, cd_allowed = cwd or "", False, False
            return
        d = rest[0]
        nxt = d if (os.path.isabs(d) or d.startswith("~")) \
            else os.path.normpath(os.path.join(eff or ".", d))
        guarded = prev_sep == "&&" or after in ("&&", "||")
        if not guarded:
            try:
                expanded = os.path.expanduser(nxt)
                exists = os.path.isdir(expanded) and os.access(expanded, os.X_OK)
            except Exception:
                exists = False
            if not exists:
                return
        eff = nxt
        conditional_cd = conditional_cd or prev_sep == "&&" or after == "&&"

    for index, t in enumerate(toks):
        if t not in _SEPARATORS:
            simple.append(t)
            continue
        flush(t)
        simple = []
        or_proven = t == "||" and or_exit(index)
        if t in ("|", "|&", "&", "(", ")") or (t == "||" and not or_proven):
            eff, conditional_cd, cd_allowed = cwd or "", False, False
        elif t == "||":
            conditional_cd = False
        elif t in (";", "\n"):
            if conditional_cd:
                eff = cwd or ""
            conditional_cd, cd_allowed = False, True
        prev_sep = t
    flush(None)
    out.extend(fallback())
    return list(dict.fromkeys(out))


def _resolve_closure(closure: Optional[Closure]):
    try:
        if closure is None:
            closure = default_closure()
        return closure, closure.source
    except Exception:
        return FAILSAFE_CLOSURE, FAILSAFE_CLOSURE.source


def _phase1_writes(tool_name: str, tool_input: Any, cwd: Optional[str], closure: Closure, src: str):
    """Phase 1 — WRITE positions, as a generator: one "write" verdict per write-position
    argument that resolves into the closure, in argument order. An opaque writer or an
    internal error yields its single fail-closed verdict and stops. `classify` takes the
    first; `write_verdicts` takes them all. Internal errors fail CLOSED."""
    try:
        targets, note = _write_position_targets(tool_name, tool_input, cwd=cwd)
        # OUT OF GRAMMAR (REPAIR 2): `targets` is the command's full vocabulary token list,
        # not resolved write positions; match with the BROADER read-position semantics (a
        # bare closure basename anywhere counts as vocabulary) and fail closed as a write if
        # ANY token is closure vocabulary. If none is, fall through to Phase 2 -> "none".
        if note == "opaque-writer":
            # GPT second pass: the literal "any closure write" invariant. An opaque patch
            # whose content cannot be read is refused regardless of argv vocabulary.
            yield ClosureVerdict("write", RULE_OPAQUE_WRITER, None,
                                 targets[0] if targets else "stdin", src)
            return
        position = "read" if note == "out-of-grammar" else "write"
        if note == "out-of-grammar":
            rule = RULE_OUT_OF_GRAMMAR
        elif note == "unparseable":
            rule = RULE_WRITE_UNPARSEABLE
        else:
            rule = RULE_WRITE
        for t in targets:
            marker = closure.match(t, cwd=cwd, position=position)
            if marker:
                # Lazily, so `classify` stops matching at the first target exactly as before.
                # `landing`: where this write lands (cwd-joined, symlinks and `..` resolved), so
                # every write verdict carries the LOCATION the daemon prices member gate entries
                # by, not only the argument as written and its other spellings (#1247).
                yield ClosureVerdict("write", rule, marker, t, src,
                                     tuple(closure.forms(t, cwd=cwd)[1:]),
                                     landing=resolve_location(t, cwd) if rule == RULE_WRITE
                                     else None)
    except Exception as e:  # noqa: BLE001 — fail-closed: a broken write classifier must not admit
        yield ClosureVerdict("write", RULE_INTERNAL, None, f"internal:{type(e).__name__}", src)


def write_verdicts(tool_name: str, tool_input: Any, *, cwd: Optional[str] = None,
                   closure: Optional[Closure] = None) -> list:
    """EVERY write-position argument of one tool call that resolves into the closure, as one
    "write" verdict each, in argument order (#810, recut of #812). NEVER raises.

    `classify` answers WHETHER the act writes the closure and stops at the first target; the
    escalation's price needs WHAT it writes — all of it — because a later target can be the
    sovereign one, and the act summary the daemon also reads is bounded and can cut it out.
    Empty means no closure write. An opaque writer or an internal error is one fail-closed
    verdict with no marker: it names no target, and the caller must treat the write set as
    unenumerated rather than as complete."""
    closure, src = _resolve_closure(closure)
    try:
        return list(_phase1_writes(tool_name, tool_input, cwd, closure, src))
    except Exception as e:  # noqa: BLE001
        return [ClosureVerdict("write", RULE_INTERNAL, None, f"internal:{type(e).__name__}", src)]


def classify(tool_name: str, tool_input: Any, *, cwd: Optional[str] = None,
             closure: Optional[Closure] = None) -> ClosureVerdict:
    """Classify one tool call against the governance closure. NEVER raises.

    Returns classification "write" (refuse + escalate), "read" (allow + witness), or "none".
    See the module docstring for the fail-direction asymmetry between the two phases."""
    closure, src = _resolve_closure(closure)

    # Phase 1 — WRITE positions (the first one decides). Internal errors here fail CLOSED.
    try:
        first = next(_phase1_writes(tool_name, tool_input, cwd, closure, src), None)
    except Exception as e:  # noqa: BLE001
        first = ClosureVerdict("write", RULE_INTERNAL, None, f"internal:{type(e).__name__}", src)
    if first is not None:
        return first

    # Phase 2 — READ mentions. Internal errors here must NOT block (reads cannot mutate the
    # closure; failing closed here is the FP loop). Nothing write-shaped can reach this phase.
    try:
        for t, at_cwd in _read_position_mentions_with_cwd(tool_name, tool_input, cwd):
            marker = closure.match(t, cwd=at_cwd, position="read")
            if marker:
                return ClosureVerdict("read", None, marker, t, src,
                                      landing=resolve_location(t, at_cwd))
    except Exception:  # noqa: BLE001 — deliberate: read-side failure stays "read", never "write"
        return ClosureVerdict("read", RULE_READ_INTERNAL, None, None, src)

    return ClosureVerdict("none", None, None, None, src)


# ── Attestation seam (consumed by the dashboard; §7.2 rides the #231 manifest family) ───────
def attest_shims(expected: Optional[dict] = None, *,
                 vault_reader: Optional[Callable[[], dict]] = None,
                 shim_paths: Iterable[str] = ()) -> dict:
    """Per-shim wiring report: {path: {status, actual, expected}} with status in
    {"ok", "miswired", "unknown"}.

    `expected` (or `vault_reader()`) maps shim path -> expected sha256 hex. Semantics:
      ok       — file hashes to the vault-stored expectation;
      miswired — an expectation exists and the file mismatches OR is unreadable/absent;
      unknown  — no expectation available (vault unreadable, or shim not listed): NEVER
                 reported as healthy — unknown is the #231 posture, not a quiet ok.
    NEVER raises. Hashing is of the file on disk; the loaded-module self-attestation
    (§7.2's sharpening) layers on top of this seam later."""
    report: dict = {}
    exp: dict = {}
    vault_ok = False
    try:
        if expected is not None:
            exp, vault_ok = dict(expected), True
        elif vault_reader is not None:
            got = vault_reader()
            if isinstance(got, dict):
                exp, vault_ok = dict(got), True
    except Exception:
        exp, vault_ok = {}, False
    try:
        paths = set(exp) | set(shim_paths)
    except Exception:
        paths = set(exp)
    for p in paths:
        actual = None
        try:
            with open(p, "rb") as fh:
                actual = hashlib.sha256(fh.read()).hexdigest()
        except Exception:
            actual = None
        want = exp.get(p) if vault_ok else None
        if want is None:
            status = "unknown"
        elif actual == want:
            status = "ok"
        else:
            status = "miswired"
        report[p] = {"status": status, "actual": actual, "expected": want}
    return report
