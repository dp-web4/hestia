#!/usr/bin/env python3
"""Build the held patch for hestia #656: escalation detail carries the act's cwd.

argv: <hestia worktree at the base> <out dir>
"""
import difflib
import hashlib
import pathlib
import re
import subprocess
import sys

WT, OUT = (pathlib.Path(a).resolve() for a in sys.argv[1:3])
sys.dont_write_bytecode = True
CLOSURE = "plugins/_shared/hestia_governance_closure.py"
MECHANISM = "plugins/_shared/hestia_gate_mechanism.py"
GATE = "plugins/_shared/hestia_single_gate.py"
SEAT = "plugins/_shared/seat_gate_boundary_test.py"
SOURCES = (CLOSURE, MECHANISM, GATE)
GT = {CLOSURE: "hooks-gt/_shared/hestia_governance_closure.py",
      MECHANISM: "hooks-gt/_shared/hestia_gate_mechanism.py",
      GATE: "hooks-gt/_shared/hestia_single_gate.py"}


def blob(path):
    return subprocess.check_output(["git", "show", "HEAD:" + path], cwd=WT).decode()


def once(text, old, new):
    assert text.count(old) == 1, ("anchor not exactly once", old[:80], text.count(old))
    return text.replace(old, new)


def patch_closure(src):
    src = once(src, """    "resolve_location",
""", """    "resolve_location",
    "effective_cwd",
""")
    src = once(src, """def _bash_write_targets(command: str) -> list:
""", '''class _WriteTargets(list):
    """A target list that also remembers the effective cwd at each append."""

    def __init__(self):
        super().__init__()
        self.eff = ""
        self.locations = []

    def append(self, target):
        self.locations.append((target, self.eff))
        super().append(target)

    def extend(self, targets):
        for target in targets:
            self.append(target)


def _cwd_model_supported(command: str, cwd: Optional[str] = None) -> bool:
    """Only literal same-shell walks whose cwd can be stated without guessing.

    Every `cd` must be the HEAD of its simple command (`builtin cd`, `command cd`, `X=1 cd`
    and any other wrapper are not modelled), take exactly ONE literal operand (a bare `cd`
    goes to $HOME; two operands are a Bash error and the shell stays put), use no option but
    `-L`, and land in a directory that EXISTS at that step. The last rule is per `cd`, not
    per write: `cd a; cd nope; cd ..` fails at `nope` in Bash and continues from `a`, which
    a check of the final directory alone would report as resolved and wrong. `cd -P` is
    refused because a later `..` is then physical while this model's is logical. Anything
    that changes how `cd` itself resolves (`set`, `shopt`, `alias`, a CDPATH assignment) is
    unknown too. An inherited CDPATH cannot be seen from here; that limit is the README's."""
    try:
        toks = _tokenize(_strip_heredoc_bodies(command))
    except Exception:
        return False
    here = os.path.expanduser(cwd) if isinstance(cwd, str) and cwd else None
    words = []
    for tok in toks + [";"]:
        if tok in _SEPARATORS and tok not in (";", "&&", "\\n"):
            return False
        if tok in _SHELL_BLOCK_KEYWORDS or tok in ("pushd", "popd", "builtin", "command") \\
                or _has_subst(tok) or tok.startswith("CDPATH="):
            return False
        if tok not in (";", "&&", "\\n"):
            words.append(tok)
            continue
        simple, words = words, []
        if simple and simple[0] in ("set", "shopt", "alias"):
            return False
        if "cd" not in simple:
            continue
        if simple[0] != "cd":
            return False
        operands = []
        for word in simple[1:]:
            if _is_punct(word):
                # A redirect on the `cd` itself: what follows is not an operand, and a
                # number right before it is the redirect's descriptor (`2>/dev/null`).
                if operands and operands[-1].isdigit():
                    operands.pop()
                break
            if word.startswith("-") and word != "-L":
                return False  # `cd -`, `cd -P`, `cd -e`, `cd --`: not modelled
            if not word.startswith("-"):
                operands.append(word)
        if len(operands) != 1:
            return False
        step = operands[0]
        if step.startswith("~"):
            # `cd ~` and `cd ~user` go where the SHELL's HOME says, exactly like a bare
            # `cd`. The gate process's HOME is not evidence of that, so both are unknown.
            return False
        if not os.path.isabs(step):
            if here is None:
                return False
            step = os.path.join(here, step)
        if not os.path.isdir(step):
            return False
        here = os.path.normpath(step)
    return True


def _bash_write_targets(command: str, *, with_cwd: bool = False) -> list:
''')
    src = once(src, """    targets, cur = [], []
""", """    targets, cur = _WriteTargets(), []
""")
    src = once(src, """                try:
                    eff = _flush_simple_command(cur, eff, targets, stdin_src, path_pinned)
                except _OutOfGrammar:
""", """                try:
                    eff = _flush_simple_command(cur, eff, targets, stdin_src, path_pinned)
                    targets.eff = eff
                except _OutOfGrammar:
""")
    src = once(src, """        try:
            eff = _flush_simple_command(cur, eff, targets, stdin_src, path_pinned)
        except _OutOfGrammar:
""", """        try:
            eff = _flush_simple_command(cur, eff, targets, stdin_src, path_pinned)
            targets.eff = eff
        except _OutOfGrammar:
""")
    return once(src, r'''    if deferred_oog:
        raise _OutOfGrammar()
    return targets


# ── Classification''', r'''    if deferred_oog:
        raise _OutOfGrammar()
    return (targets, targets.locations) if with_cwd else targets


def effective_cwd(tool_name: str, tool_input: Any, cwd: Optional[str] = None) -> dict:
    """Per-write cwd evidence, or an explicit unknown rather than a guessed location."""
    if tool_name not in ("Bash", "Shell", "run_shell_command", "shell", "exec_command", "bash") \
            or not isinstance(tool_input, dict):
        return {"cwd": cwd, "basis": "fallback", "writes": []}
    command = tool_input.get("command")
    if not isinstance(command, str) or not command.strip():
        return {"cwd": cwd, "basis": "fallback", "writes": []}
    if not _cwd_model_supported(command, cwd):
        return {"cwd": cwd, "basis": "unknown", "writes": []}
    try:
        _, writes = _bash_write_targets(command, with_cwd=True)
    except Exception:  # noqa: BLE001 — unmodelled evidence is unknown, never the harness's guess
        return {"cwd": cwd, "basis": "unknown", "writes": []}
    resolved = []
    for target, effective in writes:
        if target == "/dev/null":
            continue  # a discard, not a place the act changes
        write_cwd = resolve_location(effective, cwd) if effective else cwd
        if not write_cwd or not os.path.isdir(write_cwd):
            return {"cwd": cwd, "basis": "unknown", "writes": []}
        # One spelling per directory: a write with no `cd` before it would otherwise carry
        # the event cwd as given (`/tmp`) while one after `cd /tmp` carries the realpath
        # (`/private/tmp` on macOS).
        resolved.append((target, os.path.realpath(write_cwd)))
    return {"cwd": cwd, "basis": "resolved", "writes": resolved}


# ── Classification''')


def patch_mechanism(src):
    src = once(src, """                     resolved_targets_complete=True, refusal_rule=None):
""", """                     resolved_targets_complete=True, refusal_rule=None, event_cwd=None):
""")
    src = once(src, r'''    key: they are derived from the same act. Old daemons ignore the key; callers that omit
    it price exactly as before."""
    claim_args = {
''', r'''    key: they are derived from the same act. Old daemons ignore the key; callers that omit
    it price exactly as before. `event_cwd` rides the existing free-text detail, with per-write
    resolved locations or an explicit unknown basis (#656).
    """
    location = ""
    if isinstance(event_cwd, dict):
        basis = event_cwd.get("basis", "unknown")
        harness = event_cwd.get("cwd")
        if isinstance(harness, str) and harness.strip():
            harness = os.path.realpath(os.path.expanduser(harness))
        else:
            harness = "unknown"
        writes = event_cwd.get("writes") or []
        if basis == "resolved" and writes:
            rendered = [
                f"{target} (cwd={os.path.realpath(write_cwd)}; basis=resolved)"
                for target, write_cwd in writes[:4]
            ]
            if len(writes) > 4:
                rendered.append(f"+{len(writes) - 4} more")
            location = " Event writes: " + "; ".join(rendered) + "."
        elif basis == "unknown":
            location = f" Event cwd: UNKNOWN (basis=unknown; harness={harness})."
        else:
            location = f" Event cwd: {harness} (basis={basis})."
    elif isinstance(event_cwd, str) and event_cwd.strip():
        location = f" Event cwd: {os.path.realpath(os.path.expanduser(event_cwd))} (basis=fallback)."
    claim_args = {
''')
    return once(src, """                   + ". Nothing is asked unless the member escalates it as a deliberate act."),
""", """                   + ". Nothing is asked unless the member escalates it as a deliberate act."
                   + location),
""")


def patch_gate(src):
    return once(src, """            resolved_targets=write_set[0], resolved_targets_complete=write_set[1],
            refusal_rule=cv.rule)
""", """            resolved_targets=write_set[0], resolved_targets_complete=write_set[1],
            refusal_rule=cv.rule,
            event_cwd=closure.effective_cwd(ev.tool, ev.tool_input, ev.cwd or os.getcwd()))
""")


def patch_seat(src):
    src = once(src, """            home = fx.home(seat, stub.url)
            v, text, _ = run(seat, home, native(seat, "Write", {"file_path": gate_file(fx, seat), "content": "x"}))
            check(f"{seat}-denied", v == "deny", text)
""", """            home = fx.home(seat, stub.url)
            ev = native(seat, "Write", {"file_path": gate_file(fx, seat), "content": "x"})
            ev["cwd"] = fx.repo
            v, text, _ = run(seat, home, ev)
            check(f"{seat}-denied", v == "deny", text)
""")
    src = once(src, """            check(f"{seat}-claim-carries-resolved-target",
""", """            check(f"{seat}-claim-carries-event-cwd",
                  claims and claims[0].get("detail", "").endswith(
                      f"Event cwd: {fx.repo} (basis=fallback)."), claims)
            check(f"{seat}-claim-carries-resolved-target",
""")
    src = once(src, """                ("relative-write", "Write", {"file_path": base, "content": "x"}, dest),
                ("cd-then-touch", "Bash", {"command": f"cd {dest} && touch {base}"}, None),
                ("dotdot", "Bash", {"command": f"touch {dest}/sub/../{base}"}, None),
""", """                ("relative-write", "Write", {"file_path": base, "content": "x"}, dest),
                ("cd-then-touch", "Bash", {"command": f"cd {dest} && touch {base}"}, None),
                ("trailing-cd", "Bash", {"command": f"cd {dest} && touch {base} && cd /tmp"}, None),
                ("pushd-write", "Bash", {"command": f"pushd {dest} >/dev/null; touch {target}"}, None),
                # Bash fails the second `cd` and writes from the first directory: no location
                # may be claimed. (The write is absolute so the act is refused either way.)
                ("cd-into-missing-then-back", "Bash",
                 {"command": f"cd {dest}; cd no-such-dir; cd ..; touch {target}"}, None),
                ("builtin-cd", "Bash", {"command": f"builtin cd {dest}; touch {target}"}, None),
                # `cd ~` depends on the shell's HOME exactly as a bare `cd` does.
                ("cd-tilde", "Bash", {"command": f"cd ~; touch {target}"}, None),
                ("dotdot", "Bash", {"command": f"touch {dest}/sub/../{base}"}, None),
""")
    # Every check below sits INSIDE the `for … in enumerate(forms)` loop (20 spaces). The first
    # cut of this patch placed them after it, so they ran once, for the last form only.
    src = once(src, """                check(f"{seat}-{label}-claim-carries-resolved-location",
                      claims and want in (claims[0].get("resolved_targets") or []),
                      (want, claims and claims[0].get("resolved_targets")))
        finally:
""", """                check(f"{seat}-{label}-claim-carries-resolved-location",
                      claims and want in (claims[0].get("resolved_targets") or []),
                      (want, claims and claims[0].get("resolved_targets")))
                detail = claims[0].get("detail", "") if claims else ""
                seen_labels.append(label)
                if label == "relative-write":
                    check(f"{seat}-{label}-claim-carries-fallback-cwd",
                          detail.endswith(f"Event cwd: {os.path.realpath(dest)} (basis=fallback)."), detail)
                elif label in ("pushd-write", "cd-into-missing-then-back", "builtin-cd", "cd-tilde"):
                    check(f"{seat}-{label}-cwd-is-explicitly-unknown",
                          "Event cwd: UNKNOWN (basis=unknown;" in detail
                          and "Event writes:" not in detail, detail)
                else:
                    expected_cwd = os.path.realpath(dest if label in ("cd-then-touch", "trailing-cd") else fx.repo)
                    check(f"{seat}-{label}-claim-carries-effective-cwd",
                          f"(cwd={expected_cwd}; basis=resolved)" in detail, detail)
                if label == "trailing-cd":
                    check(f"{seat}-{label}-does-not-use-the-final-directory",
                          "cwd=/tmp; basis=resolved" not in detail, detail)
            # The detail checks are per form: prove the loop reached every one of them.
            check(f"{seat}-every-form-was-checked", seen_labels == [f[0] for f in forms], seen_labels)
        finally:
""")
    return once(src, """            for n, (label, tool, ti, cwd) in enumerate(forms, start=40):
                mark = len(stub.calls)
""", """            seen_labels = []
            for n, (label, tool, ti, cwd) in enumerate(forms, start=40):
                mark = len(stub.calls)
""")


def diff(path, old, new):
    hdr = f"diff --git a/{path} b/{path}\n"
    return hdr + "".join(difflib.unified_diff(old.splitlines(True), new.splitlines(True), f"a/{path}", f"b/{path}"))


def hunks(section):
    out, cur = [], None
    for line in section.splitlines(keepends=True)[1:]:
        if line.startswith("@@ "):
            m = re.match(r"@@ -(\d+)(?:,(\d+))?", line)
            cur = {"start": int(m.group(1)) - 1, "old": [], "new": []}
            out.append(cur)
        elif cur is not None and not line.strip():
            cur["old"].append(line)
            cur["new"].append(line)
        elif cur is not None and line[:1] in " +-" and not line.startswith(("--- ", "+++ ")):
            if line[0] in " -":
                cur["old"].append(line[1:])
            if line[0] in " +":
                cur["new"].append(line[1:])
    return out


def strict_apply(old_text, section):
    lines = old_text.splitlines(keepends=True)
    out, pos = [], 0
    for h in hunks(section):
        start = max(h["start"] if h["old"] else h["start"] + 1, 0)
        out.extend(lines[pos:start])
        assert lines[start:start + len(h["old"])] == h["old"], ("strict", start)
        out.extend(h["new"])
        pos = start + len(h["old"])
    out.extend(lines[pos:])
    return "".join(out)


def sections(text):
    return {sec.splitlines()[0].split(" b/", 1)[1]: sec for sec in text.split("diff --git ")[1:]}


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    revised = {CLOSURE: patch_closure(blob(CLOSURE)),
               MECHANISM: patch_mechanism(blob(MECHANISM)),
               GATE: patch_gate(blob(GATE)),
               SEAT: patch_seat(blob(SEAT))}
    for path, text in revised.items():
        (OUT / pathlib.Path(path).name).write_text(text, encoding="utf-8")

    sys.path.insert(0, str(WT / "tools"))
    import hooks_gt
    assert hooks_gt.check(WT) == [], hooks_gt.check(WT)
    src_abs = {WT / path: revised[path] for path in SOURCES}
    real_read = pathlib.Path.read_bytes

    def served(self):
        if self.resolve() in src_abs:
            return src_abs[self.resolve()].encode()
        return real_read(self)

    pathlib.Path.read_bytes = served
    try:
        gt_out = OUT / "gt.part"
        n = hooks_gt.emit_patch(WT, gt_out)
        tree = hooks_gt.build(WT)
    finally:
        pathlib.Path.read_bytes = real_read
    print(f"hooks_gt emitted {n} files")

    body = "".join(diff(path, blob(path), revised[path]) for path in SOURCES)
    body += gt_out.read_text(encoding="utf-8") + diff(SEAT, blob(SEAT), revised[SEAT])
    body = re.sub(r"(?m)^ $", "", body)
    gt_out.unlink()
    sha = hashlib.sha256(body.encode()).hexdigest()
    (OUT / f"{sha}.patch").write_text(body, encoding="utf-8")
    for path, sec in sections(body).items():
        got = strict_apply(blob(path), sec)
        want = revised[path] if path in revised else tree[path].decode()
        assert got == want, f"verify: {path}"
        print(f"  ok  {path}")
    for path, gt_path in GT.items():
        assert hooks_gt.strip_header(tree[gt_path]) == revised[path].encode()
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=WT).decode().strip()
    print(f"base {head}\npatch {OUT / (sha + '.patch')}\nsha256 {sha}")


main()
