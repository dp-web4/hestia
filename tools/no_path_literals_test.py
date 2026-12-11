#!/usr/bin/env python3
"""Release-blocking: the runtime tree carries NO hardcoded machine paths and NO default-root
fallbacks. The directive is zero; this file holds the line at today's count and moves it
only downward.

THE DIRECTIVE (dp, 2026-09-03, verbatim in docs/PRD_CONFIG_FROM_VAULT.md §0): runtime code
MUST NOT contain hardcoded paths. Paths reference environment variables; the variables are
stored in the vault, rendered from it at startup, and integrity-checked against it (#898
render+check substrate; #921 operator write door; the hook-side consumer is the open step).
A fallback IS a hardcoded path: `os.getenv("HESTIA_HOME", "~/.hestia")` fails exactly as
`"~/.hestia"` does. This file exists because that fallback shipped in #943 and every
reviewer — including the one who had just written the certification criteria — read it as
an improvement. It was held the same day. A rule that only lives in prose is a rule that
gets re-derived and re-violated; this one is now a test.

THE ONE PERMITTED EXCEPTION, STATED SO IT DOES NOT BECOME TWO. HESTIA_HOME is the single
bootstrap locator — causally there must be one, because the vault cannot supply the path
needed to open it. It still has no permitted VALUE in code: a resolver may read it and MUST
fail closed when it is absent. `os.getenv("HESTIA_HOME")` with no default passes; with any
default it fails. Everything downstream derives RELATIVE paths from that authoritative root.

TWO SHAPES THIS FILE DOES NOT REPORT, AND WHY (each is a C10-style declared exception —
named here, justified here, so a reviewer can disagree with the justification rather than
discover the silence):
  * `os.fspath(entry) or os.getcwd()` inside the authority loader's sys.path canonicalization.
    Python spells "current directory" as the EMPTY sys.path entry; resolving '' to a real
    path so it can be compared is not choosing a root, it is naming the one Python already
    chose. Selecting authority happens one line earlier and is scanned.
  * `(cwd or os.getcwd())` in the scope resolvers, where `cwd` is the EVENT's cwd and the
    thing being resolved is the ACT's relative target (`git add foo` means foo under the cwd
    the act runs in). That is data about the act, not a root for the resolver.
  Anything else spelled `or os.getcwd()`, `= os.getcwd()` or `return os.getcwd()` IS a root
  fallback and is reported: `detect_workspace` walking up from cwd and returning cwd when no
  marker is found (the 2026-09-03 cutover failure), `WORKSPACE = <env read> or os.getcwd()`,
  and the launch-cwd dynamic scope grant (`env or os.getcwd()` — a grant derived from where
  the process happens to be is authority from location).

PINNED, NOT EXPECTED-TO-FAIL (house idiom — hestia_governance_closure_test's OPEN-DEFECT
PINS, gate_false_refusal_test's _STILL_OPEN). tools/ci_discovery.py runs every *_test.py
under bare python3, and a file that cannot go green cannot land on main. So:
  * PINNED_BASELINE records today's per-file CODE hit count, measured on origin/main.
  * test_no_new_path_literals goes RED if any file's count RISES (a new literal — that is
    the release-blocking half, and it fires the day it is introduced) and RED if any
    count FALLS without the pin being updated (good news must be recorded, not silently
    absorbed, or the pin drifts into meaninglessness).
  * test_the_directive_is_not_yet_met goes RED the day the total reaches zero, and its
    message says: delete both pins, assert zero, and this file becomes the directive.

DISCRIMINATING POWER, MEASURED BEFORE TRUSTING IT (2026-09-04). The pin is PER FILE AND PER
CLASS, not a per-file total — because #943 was literal-NEUTRAL by count: it replaced one line
matching [tilde-hestia]+[expanduser-tilde] with one line matching [tilde-hestia]+
[getenv-path-default]. A total-count pin passes that substitution; a per-class pin reports
[getenv-path-default] 0 -> 1 on each of the five files. Measured on gpt/single-gate-collapse
at 97f659d (without the hunk) versus the same tree with it: the per-class pin goes RED on all
five files, the per-file total does not move. What no pin catches: replacing one literal with
another of the SAME class. That is still a literal, still counted, still the directive's
problem — but not a regression this file can see.

WHAT IS SCANNED — two declared sets, two pins, one rule (#944 §6: "a release-blocking scan
over runtime/deploy/config source"). Sets are declarations, not globs (#481/#525 ruling).
  RUNTIME: the modules RUNTIME_MANIFEST.txt installs, the four seat gate shims, each seat's
    other hook scripts (witness.py, observe.sh, hydrate.sh where the seat has them), and the
    template when the manifest ships the single gate.
  DEPLOY: the systemd unit templates, the from-main deploy unit/timer/script, and the
    installers that write unit files or resolve HESTIA_HOME. `%h/.hestia` in a unit file is
    the literal that makes HESTIA_HOME look "supplied" while being hardcoded one layer out —
    #944 names it explicitly, so it is counted, not grandfathered.
  NOT (yet) SCANNED, stated so nobody assumes it: the daemon (`core/src/*.rs`), the operator
    app (`app/`), the plugin SDKs. Those carry literals too (measured 2026-09-05: 20+ files).
    Extending this file there is the §6 work that remains after the Python/deploy surfaces.
Tests, docs and tools are not runtime. Comments and docstrings are scanned and reported
separately: a literal in prose is not a defect, but it is exactly where the next copy is
pasted from. For non-Python files a line whose first non-blank character is `#` is prose.

FAIL DIRECTION. An unreadable runtime file, a missing manifest, or an unset pin is a
FAILURE — never clean by absence.

Run:  python3 tools/no_path_literals_test.py
      HESTIA_RUNTIME_ROOT=<dir> python3 tools/no_path_literals_test.py   (an alternate tree)
"""
from __future__ import annotations

import ast
import io
import os
import re
import sys
import tokenize

ROOT = os.getenv("HESTIA_RUNTIME_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_HOOK = "pre_" + "tool_" + "use.py"
_GEM = "before_" + "tool.py"

# (class, regex, why it is a defect)
PATTERNS = [
    ("tilde-hestia",        r"~/\.hestia",
     "the daemon home spelled as a literal; must come from the vault-backed env root"),
    ("abs-home",            r"(?<![\w/])/home/[A-Za-z0-9_]",
     "a machine-specific absolute path"),
    ("abs-mnt",             r"(?<![\w/])/mnt/",
     "a machine-specific mount path"),
    ("expanduser-tilde",    r"expanduser\(\s*[\"']~",
     "expanding a tilde literal is a hardcoded home"),
    ("getenv-path-default", r"(?:getenv|environ\.get)\(\s*[\"'](?:HESTIA_[A-Z0-9_]*(?:HOME|DIR|ROOT|PATH|FILE|IDENTITY|WORKSPACE)|[A-Z0-9_]+)[\"']\s*,\s*(?:[\"'][~/]|str\(|os\.path|Path\(|DEFAULT_)",
     "an env read WITH a path-shaped default — literal or via a constant: the default is a hardcoded path (the #943 class)"),
    ("cwd-root-fallback",   r"(?:\bor\s+os\.getcwd\(\)|return\s+os\.getcwd\(\)|=\s*os\.getcwd\(\)\s*$)",
     "cwd used as a ROOT: layout inference, not authority"),
    ("checkout-inference",  r"parents\[\d\]|dirname\(\s*dirname\(",
     "resolving a root from __file__: checkout inference, not authority"),
    ("unit-home-hestia",    r"%h/\.hestia",
     "a systemd specifier spelling the daemon home: HESTIA_HOME supplied by a literal one layer out (#944)"),
    ("shell-home-default",  r":-\$\{?HOME\}?/|:-~/|:-/home/|:-/mnt/",
     "a shell parameter default that is a home/machine path: the #943 class in sh"),
    ("shell-home-hestia",   r"\$\{?HOME\}?/\.hestia",
     "the daemon home composed from $HOME: a hardcoded layout, not a vault-backed value"),
    ("tilde-workspace",     r"~/ai-workspace|~/ai-agents",
     "the workspace spelled as a literal (#944)"),
    ("abs-tmp-state",       r"(?<![\w/])/tmp/hestia",
     "hestia state at a literal location under /tmp"),
]

# Declared exceptions: (class, substring, structural scope, justification).
# Scope None means any scanned runtime line. "harness-registration" means the matching string
# literal must live structurally inside HARNESS["registrations"]; any other scope is an exact
# repo-relative filename. The same spelling outside that structure or file is a defect. Add a
# row only with a justification a reviewer can reject.
ALLOWED = [
    ("cwd-root-fallback", "os.fspath(entry) or os.getcwd()", None,
     "canonicalizing the EMPTY sys.path entry, which Python defines as cwd; not selecting authority"),
    ("cwd-root-fallback", "(cwd or os.getcwd())", None,
     "resolving the ACT's relative target against the event cwd; data about the act, not a root"),
    ("cwd-root-fallback", "pwd = cwd or os.getcwd()", None,
     "#1232's shell path judge: the same act-relative resolution as the row above (relative words "
     "in a command are resolved against the event cwd); data about the act, not a root"),
    ("expanduser-tilde", 'os.path.expanduser("~")]', "plugins/_shared/hestia_gate_core.py",
     "#1329's curl config probe models the client's own HOME-relative .curlrc lookup; data about "
     "the act, not a Hestia authority root"),
    ("expanduser-tilde", 'home = os.path.expanduser("~")', "plugins/_shared/hestia_gate_core.py",
     "#1329's HTTPie-family config probe models the client's own HOME-relative lookup; data about "
     "the act, not a Hestia authority root"),
    # One-gate stage C: these defaults are data about where the HARNESS itself records this hook,
    # used only to read the timeout the harness enforces. They are allowed ONLY as string literals
    # under HARNESS["registrations"]; an identical fallback anywhere else remains a hardcoded path.
    ("shell-home-default", "${CLAUDE_CONFIG_DIR:-~/.claude}/", "harness-registration",
     "Claude Code HARNESS registration location; data about the harness, not Hestia authority"),
    ("shell-home-default", "${CODEX_HOME:-~/.codex}/", "harness-registration",
     "Codex HARNESS registration location; data about the harness, not Hestia authority"),
    ("getenv-path-default", 'os.environ.get("HESTIA_PLUGIN_ID", DEFAULT_PLUGIN_ID)', None,
     "the witness shim's member-id default, not a path: the one identity line per shim (the rest is "
     "byte-identical across harnesses); matched only because the class flags any DEFAULT_ constant"),
]

# Per-file, per-class CODE hit counts on origin/main, measured 2026-09-04 at cc64864 by running
# this file with HESTIA_RUNTIME_ROOT pointing at a clean origin/main worktree. A file absent
# here is "unpinned" and RED. None until measured — an unset pin is a failure, so this file
# cannot pass by accident before its first measurement. Deploy-set rows are pinned in the
# same dict; the two sets share one rule.
#
# 2026-09-05: claude-code's two hooks FELL (6 -> 2 and 1 -> 0) when that seat became the first
# consumer of the vault projection (#944): every `~/.hestia` default and every `expanduser("~")`
# root left the bootstrap path. Recorded here rather than absorbed, because a pin that only ever
# rises is a ratchet that forgot which direction it was supposed to turn.
PINNED_BASELINE: dict | None = {
    # RUNTIME set
    "plugins/_shared/hestia_gate_core.py":          {"cwd-root-fallback": 3, "expanduser-tilde": 1, "tilde-hestia": 1},
    # 2026-10-04 (one-gate stage C): the four shims FELL to zero counted hits (every seat-local
    # default left with the seat-local law; the HARNESS registration locations are a declared
    # exception above), the mechanism 2 -> 1, and the common gate and template are pinned at 0.
    "plugins/_shared/hestia_gate_mechanism.py":     {"getenv-path-default": 1},
    "plugins/_shared/hestia_governance_closure.py": {},
    "plugins/_shared/hestia_shell_classifier.py":   {},
    "plugins/_shared/hestia_single_gate.py":        {},
    "plugins/_template/shim_template.py":           {},
    "plugins/claude-code/hooks/" + _HOOK:      {},
    # 2026-09-28: the #977 pair below (gate cache writer + witness reader, each carrying
    # /tmp/hestia-actions) became ONE literal in the shared witness core, which owns both halves
    # of the seam for every harness (findings/per-harness-witness-drift-2026-09-28.md). Net: 3 -> 1
    # (the codex witness's getenv default went with its private copy). It still retires under #944.
    "plugins/_shared/hestia_witness_core.py":       {"abs-tmp-state": 1},
    "plugins/codex/hooks/" + _HOOK:                 {},
    "plugins/kimi/hooks/" + _HOOK:                  {},
    "plugins/gemini/hooks/" + _GEM:                 {},
    # 2026-09-06: RISES 0 -> 1, and the direction is the point. `ACTIONS_DIR` is now declared
    # on BOTH sides of the Pre→Post contract, because the outcome hook must read the action id
    # the gate cached rather than begin a second action (#977: measured 4,121 outcomes and 450
    # gated decisions sharing zero `action_id`). The literal is that contract's only carrier,
    # and moving it to the vault in the same change would make a failed join impossible to
    # attribute to the repair or to the migration. It retires under #944, as ONE pair with the
    # pre-hook's `abs-tmp-state: 1` below — a lone survivor here means the two sides diverged,
    # which is the failure mode the whole issue is about.
    "plugins/claude-code/hooks/witness.py":    {},
    "plugins/codex/hooks/witness.py":               {},
    "plugins/kimi/hooks/witness.py":                {},
    "plugins/gemini/hooks/witness.py":              {},
    "plugins/kimi/hooks/observe.sh":                {"shell-home-default": 1},
    "plugins/kimi/hooks/hydrate.sh":                {"shell-home-default": 3},
    "plugins/gemini/hooks/observe.sh":              {"shell-home-default": 1},
    "plugins/gemini/hooks/hydrate.sh":              {"shell-home-default": 1},
    # DEPLOY set
    "deploy/templates/hestia.service":              {"unit-home-hestia": 3},  # #581 direct exec drops the shell wrapper
    "deploy/from-main/hestia-deploy.service":       {"unit-home-hestia": 2},
    "deploy/from-main/hestia-deploy.timer":         {},
    "deploy/from-main/hestia-deploy-check.service": {"unit-home-hestia": 1},
    "deploy/from-main/hestia-deploy-check.timer":   {},
    "deploy/from-main/hestia-deploy.sh":            {"shell-home-default": 3, "shell-home-hestia": 2},
    "deploy/fleet/install.sh":                      {"shell-home-hestia": 2},  # #1444 unit, #1443 gate step
    "deploy/install-members.sh":                    {"shell-home-default": 1, "shell-home-hestia": 1},
}

_FAILS: list[str] = []          # every counted code hit, "rel:line  [class]  text"
_INFRA: list[str] = []          # the scan could not measure: unreadable manifest / file
_HITS: dict[str, dict | None] = {}  # rel -> {class: count}; None = unreadable
_PROSE: list[str] = []          # hits in comments/docstrings, reported never counted
_ALLOWED_HITS: list[str] = []   # hits absorbed by a declared exception, with its reason


def runtime_set() -> list[str]:
    manifest = os.path.join(ROOT, "plugins", "_shared", "RUNTIME_MANIFEST.txt")
    try:
        names = [ln.strip() for ln in open(manifest, encoding="utf-8")
                 if ln.strip() and not ln.lstrip().startswith("#")]
    except OSError as exc:
        _INFRA.append(f"manifest unreadable: {manifest}: {exc}")
        return []
    if not names:
        _INFRA.append(f"manifest is empty: {manifest}")
        return []
    files = ["plugins/_shared/" + n for n in names]
    files += ["plugins/claude-code/hooks/" + _HOOK, "plugins/codex/hooks/" + _HOOK,
              "plugins/kimi/hooks/" + _HOOK, "plugins/gemini/hooks/" + _GEM]
    files += _SEAT_HOOKS
    if "hestia_single_gate.py" in names:
        files.append("plugins/_template/shim_template.py")
    return files


# The seats' other hook scripts — runtime on the seat, so runtime here. Declared, not globbed.
_SEAT_HOOKS = [
    "plugins/claude-code/hooks/witness.py",
    "plugins/codex/hooks/witness.py",
    "plugins/kimi/hooks/witness.py", "plugins/gemini/hooks/witness.py",
    "plugins/kimi/hooks/observe.sh", "plugins/kimi/hooks/hydrate.sh",
    "plugins/gemini/hooks/observe.sh", "plugins/gemini/hooks/hydrate.sh",
]

# Deployment surfaces (#944 §6). Declared, not globbed.
DEPLOY_SET = [
    "deploy/templates/hestia.service",
    "deploy/from-main/hestia-deploy.service",
    "deploy/from-main/hestia-deploy.timer",
    "deploy/from-main/hestia-deploy-check.service",
    "deploy/from-main/hestia-deploy-check.timer",
    "deploy/from-main/hestia-deploy.sh",
    "deploy/fleet/install.sh",
    "deploy/install-members.sh",
]


def _prose_lines(src: str):
    comments, docstrings = set(), set()
    try:
        for tok in tokenize.generate_tokens(io.StringIO(src).readline):
            if tok.type == tokenize.COMMENT:
                comments.add(tok.start[0])
            elif tok.type == tokenize.STRING and tok.string.startswith(('"""', "'''")):
                docstrings.update(range(tok.start[0], tok.end[0] + 1))
    except (tokenize.TokenError, SyntaxError):
        pass  # everything counts as code — fail closed
    return comments, docstrings


def _harness_registration_string_lines(src: str) -> set[int]:
    """Line numbers of string literals structurally inside HARNESS["registrations"]."""
    try:
        tree = ast.parse(src)
    except SyntaxError:
        return set()
    lines = set()
    for node in tree.body:
        if not (isinstance(node, ast.Assign)
                and any(isinstance(t, ast.Name) and t.id == "HARNESS" for t in node.targets)
                and isinstance(node.value, ast.Dict)):
            continue
        for key, value in zip(node.value.keys, node.value.values):
            if not (isinstance(key, ast.Constant) and key.value == "registrations"):
                continue
            for sub in ast.walk(value):
                if isinstance(sub, ast.Constant) and isinstance(sub.value, str):
                    lines.add(sub.lineno)
    return lines


def _matching_exception(rel: str, ln: int, line: str, cls: str,
                        harness_registration_lines: set[int]):
    return next((
        a for a in ALLOWED
        if a[0] == cls and a[1] in line
        and (a[2] is None or a[2] == rel
             or (a[2] == "harness-registration" and ln in harness_registration_lines))
    ), None)


def scan(rel: str) -> int:
    path = os.path.join(ROOT, rel)
    try:
        src = open(path, encoding="utf-8").read()
    except OSError as exc:
        _INFRA.append(f"{rel}: unreadable ({exc}) — never clean by absence")
        _HITS[rel] = None
        return -1
    if rel.endswith(".py"):
        comments, docstrings = _prose_lines(src)
        harness_registration_lines = _harness_registration_string_lines(src)
    else:
        comments, docstrings = set(), set()
        harness_registration_lines = set()
    per: dict[str, int] = {}
    n = 0
    for ln, line in enumerate(src.split("\n"), 1):
        prose = ln in docstrings or line.lstrip().startswith("#")
        code_part = "" if prose else (line.split("#", 1)[0] if ln in comments else line)
        for cls, pat, _why in PATTERNS:
            if prose:
                if re.search(pat, line):
                    _PROSE.append(f"{rel}:{ln}  [{cls}]  {line.strip()[:88]}")
                continue
            if not re.search(pat, code_part):
                continue
            allowed = _matching_exception(rel, ln, line, cls, harness_registration_lines)
            if allowed:
                _ALLOWED_HITS.append(f"{rel}:{ln}  [{cls}]  allowed: {allowed[3]}")
                continue
            _FAILS.append(f"{rel}:{ln}  [{cls}]  {line.strip()[:88]}")
            per[cls] = per.get(cls, 0) + 1
            n += 1
    _HITS[rel] = per
    return n


def _scan_all() -> None:
    if _HITS:
        return
    for rel in runtime_set():
        scan(rel)
    for rel in DEPLOY_SET:
        scan(rel)


def test_the_runtime_set_was_measured():
    """Never clean by absence. The first version routed an unreadable manifest into the hit
    list, where nothing asserted on it — so a tree with NO manifest scanned zero files and the
    pin test PASSED on an empty measurement. Found while adding the pytest channel the review
    asked for (GPT on #947); the review was about delivery, the hole was about evidence."""
    _scan_all()
    assert not _INFRA, "the scan could not measure the runtime set:\n  " + "\n  ".join(_INFRA)
    assert _HITS, "no runtime file was scanned — an empty measurement is not a clean one"


def test_every_declared_exception_is_live():
    """A declared exception that matches nothing is stale or misspelled, and a stale exception
    is a hole waiting for a line to fall into it. Each ALLOWED row must absorb at least one
    hit on the tree it was declared against — this file's own tree. Under HESTIA_RUNTIME_ROOT
    the scan is measuring a DIFFERENT tree, where an exception written for this one may
    legitimately match nothing (the collapse branch moved gemini's cwd line); that is not
    staleness, so the check is skipped there rather than reported as a defect."""
    _scan_all()
    if os.getenv("HESTIA_RUNTIME_ROOT"):
        return
    for cls, needle, scope, why in ALLOWED:
        assert any(f"[{cls}]" in h and why in h for h in _ALLOWED_HITS), (
            f"declared exception [{cls}] {needle!r} scope={scope!r} absorbed no hit — "
            f"retire it or fix it: {why}")


def test_file_scoped_exceptions_do_not_cover_other_files():
    gate = "plugins/_shared/hestia_gate_core.py"
    other = "plugins/member-mesh/hestia-mesh.py"
    for line in ('homes = [os.path.expanduser("~")]',
                 'home = os.path.expanduser("~")'):
        assert _matching_exception(gate, 1, line, "expanduser-tilde", set()) is not None
        assert _matching_exception(other, 1, line, "expanduser-tilde", set()) is None


def test_prose_is_reported_not_counted():
    """A line is prose or code, never both. A tokenizer slip that classified one line into
    both lists would count a docstring literal as a defect AND report it as prose — the count
    would be wrong and the report would say why it was right."""
    _scan_all()
    counted = {h.split("  [")[0] for h in _FAILS}
    prose = {h.split("  [")[0] for h in _PROSE}
    assert not (counted & prose), f"lines classified as both prose and code: {sorted(counted & prose)}"


def test_no_new_path_literals():
    """RED if any runtime file gained a literal in any class (release-blocking, fires the day it
    lands), and RED if any class lost one without the pin being updated (record the good news)."""
    _scan_all()
    assert PINNED_BASELINE is not None, (
        "PINNED_BASELINE is unset: measure origin/main and record it. An unset pin cannot pass.")
    unreadable = [r for r, per in _HITS.items() if per is None]
    assert not unreadable, f"unreadable runtime files (never clean by absence): {unreadable}"
    unpinned = [r for r in _HITS if r not in PINNED_BASELINE]
    rose, fell, rose_keys = [], [], set()
    for rel, per in _HITS.items():
        pin = PINNED_BASELINE.get(rel, {})
        for cls in sorted(set(per) | set(pin)):
            a, b = pin.get(cls, 0), per.get(cls, 0)
            if b > a:
                rose.append(f"{rel} [{cls}]: pinned {a}, now {b}")
                rose_keys.add((rel, cls))
            elif b < a:
                fell.append(f"{rel} [{cls}]: pinned {a}, now {b}")
    assert not rose, (
        "NEW hardcoded path(s) in the runtime tree — the directive is zero and this is the "
        "release-blocking half:\n  " + "\n  ".join(rose)
        + "\n  hits:\n    " + "\n    ".join(
            h for h in _FAILS if any(h.startswith(r + ":") and f"[{c}]" in h for r, c in rose_keys)))
    assert not unpinned, (
        "runtime file(s) not in the pin — a new runtime module must land with its literals "
        "recorded (or at zero): " + ", ".join(f"{r} {_HITS[r]}" for r in unpinned))
    assert not fell, (
        "literal count FELL — good; update PINNED_BASELINE so the pin holds the new line:\n  "
        + "\n  ".join(fell))


def test_the_directive_is_not_yet_met():
    """Green while the total is above zero. RED the day it reaches zero — and that is the
    signal to delete both pins and make `assert total == 0` the whole test."""
    _scan_all()
    total = sum(sum(per.values()) for per in _HITS.values() if per)
    assert total > 0, (
        "the runtime tree has ZERO path literals. Delete PINNED_BASELINE and this test; "
        "make test_no_new_path_literals assert a total of zero. The directive is met.")


ALL = [test_the_runtime_set_was_measured, test_every_declared_exception_is_live,
       test_file_scoped_exceptions_do_not_cover_other_files,
       test_prose_is_reported_not_counted, test_no_new_path_literals,
       test_the_directive_is_not_yet_met]


def teardown_module(module):
    """The house channel (ci_selfexec_test): whatever the scan could not measure is delivered
    to pytest here as well as by the test above, so a partial measurement cannot read as a
    pass under either invocation."""
    assert not _INFRA, _INFRA


def main() -> int:
    _scan_all()
    print(f"no-path-literals — runtime tree under {ROOT}")
    for rel, per in _HITS.items():
        pin = (PINNED_BASELINE or {}).get(rel)
        if per is None:
            flag, n = "UNREAD", -1
        else:
            n = sum(per.values())
            if pin is None:
                flag = "UNPIN "
            elif any(per.get(c, 0) > pin.get(c, 0) for c in per):
                flag = "RISE  "
            elif any(per.get(c, 0) < pin.get(c, 0) for c in pin):
                flag = "FELL  "
            else:
                flag = "ok    "
        print(f"  {flag}  {rel:<46} code={n:<3} {dict(sorted(per.items())) if per else ''}")
    total = sum(sum(per.values()) for per in _HITS.values() if per)
    print(f"\n  total code hits: {total}   prose-only: {len(_PROSE)}   allowed: {len(_ALLOWED_HITS)}")
    if _ALLOWED_HITS:
        print("  declared exceptions:")
        for h in _ALLOWED_HITS:
            print("    " + h)
    failed = []
    for t in ALL:
        try:
            t()
            print(f"PASS {t.__name__}")
        except AssertionError as e:
            failed.append(t.__name__)
            print(f"FAIL {t.__name__} :: {e}")
    if os.getenv("NO_PATH_LITERALS_LIST") == "1":
        print("\nall code hits:")
        for h in _FAILS:
            print("   ", h)
    print()
    print("OK" if not failed else f"FAILED: {failed}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
