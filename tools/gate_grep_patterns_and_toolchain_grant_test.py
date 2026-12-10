#!/usr/bin/env python3
"""Command scope: grep-family PATTERN operands, and a toolchain reached by GRANT (SAGE #368, #1241 recut).

Measured 2026-10-05 on 2,187 legion-being calls replayed through the one gate with the being under
its SEAT's workspace (dp's ruling: a being judged by anything else is judged by a different law
than its seat): SAGE #368, which hands the gate the composed command, denied 37/37 `check` and
84/84 `game` ("'miniforge3' is not granted": the sandbox's `--ro-bind <home>/miniforge3` and the
interpreter itself) and one `search` ("'[^' is not granted": a fragment of the being's own regex).

The recut (cbp-claude's review of #1241, 2026-10-14): patterns are recognised INSIDE the shell
grammar (`_CMD_SPECS`, `_Found.patterns`), never by rewriting the command text. #1241's text mask
re-quoted `"$(...)"` as an inert `'$(...)'` and admitted acts main refuses; those rows are the
must-deny regressions below.

The toolchain (#1377, Nova's HOLD): the first apply exempted roots named by an environment variable,
HESTIA_TOOL_ROOTS. Nothing proved a governed member could not set it (a seat's systemd unit is inside
its own grant on Legion), and the exemption was lexical, so a symlink under the root read an ungranted
repo. Removed. The being's interpreter is reached by an operator's recursive `path:<root>/**` grant:
vault-held, witnessed, revocable, matched on the realpath.

Run:  ./tools/gate_grep_patterns_and_toolchain_grant_test.py
      HESTIA_SCOPE_BATTERY_CORE=<path> ./tools/gate_grep_patterns_and_toolchain_grant_test.py   (a staged core)
"""
from __future__ import annotations

import importlib.util
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins" / "_shared"))
_staged = os.getenv("HESTIA_SCOPE_BATTERY_CORE")
if _staged:
    _spec = importlib.util.spec_from_file_location("hestia_gate_core", _staged)
    G = importlib.util.module_from_spec(_spec)
    sys.modules["hestia_gate_core"] = G
    _spec.loader.exec_module(G)
else:
    import hestia_gate_core as G  # noqa: E402

FAIL = []


def check(name, cond, detail=""):
    print(("  ok    " if cond else "  FAIL  ") + name + ("" if cond else f"  {detail}"))
    if not cond:
        FAIL.append(name)


def main() -> int:
    ws = tempfile.mkdtemp(prefix="ws-")
    for d in ("granted/sub", "tools/conda/bin", "other"):
        os.makedirs(f"{ws}/{d}")
    open(f"{ws}/other/x", "w").close()
    open(f"{ws}/granted/f", "w").close()
    scopes = ("granted",)

    def reach(c):
        return G.command_scope_reach(c, scopes, ws, cwd=f"{ws}/granted")

    def denied(c, off=None):
        ok, o, _ = reach(c)
        return (not ok) and (off is None or o == off or (o or "").startswith(off)), o

    # ---- the toolchain is an operator's RECURSIVE PATH GRANT, never an environment variable ----
    conda = f"{ws}/tools/conda"
    check_line = (f"bwrap --ro-bind {conda} {conda} --setenv PATH {conda}/bin:/usr/bin "
                  f"{conda}/bin/python3 -m pytest {ws}/granted/sub")
    granted_tool = scopes + (f"path:{conda}/**",)

    def reach_with(c, sc):
        return G.command_scope_reach(c, sc, ws, cwd=f"{ws}/granted")

    ok, off, _ = reach(check_line)
    check("without a grant, the interpreter is an ungranted reach (unchanged)", not ok and off == "tools", off)
    ok, off, _ = reach_with(check_line, granted_tool)
    check("an operator's recursive grant on the toolchain admits the check-shaped line", ok, off)
    ok, off, _ = reach_with(f"{conda}/bin/python3 {ws}/other/stepper.py --instance {ws}/granted", granted_tool)
    check("operands outside the granted toolchain are still judged (game-shaped line)", not ok and off == "other", off)
    ok, off, _ = reach_with(f"cat {ws}/tools/condaX/secret", granted_tool)
    check("a sibling of the granted root is not under it (boundary, not prefix)", not ok, off)
    ok, off, _ = reach_with(f"{conda}/bin/python3 -c pass", scopes + (f"path:{conda}",))
    check("an EXACT grant on the root does not reach its interpreter", not ok, off)

    os.symlink(f"{ws}/other", f"{conda}/escape")
    ok, off, _ = reach_with(f"cat {conda}/escape/x", granted_tool)
    check("must deny: a symlink under the granted toolchain into an ungranted dir (realpath)", not ok and off == "other", off)
    secret = tempfile.mkdtemp(prefix="s-")
    os.makedirs(f"{secret}/.ssh")
    open(f"{secret}/.ssh/id_x", "w").close()
    os.symlink(f"{secret}/.ssh/id_x", f"{conda}/link")
    ok, off, _ = reach_with(f"cat {conda}/link", granted_tool)
    check("egress is judged before the grant: a link to a forbidden target denies", not ok and ".ssh" in (off or ""), off)

    # A caller-set environment is not authority: the variable #1377 first shipped does nothing,
    # whether it is in the gate's own environment or written as a prefix on the command.
    name = "HESTIA_TOOL_" + "ROOTS"
    os.environ[name] = conda
    try:
        ok, off, _ = reach(check_line)
        check("must deny: HESTIA_TOOL_ROOTS in the gate's environment grants nothing", not ok and off == "tools", off)
        ok, off, _ = reach(f"{name}={conda} {check_line}")
        check("must deny: HESTIA_TOOL_ROOTS as a command prefix grants nothing", not ok, off)
        ok, off, _ = reach(f"cat {conda}/escape/x")
        check("must deny: the symlink escape #1377 admitted under HESTIA_TOOL_ROOTS", not ok and off in ("tools", "other"), off)
    finally:
        os.environ.pop(name, None)
    check("the gate core carries no tool-roots declaration", not hasattr(G, "TOOL_ROOTS_ENV") and not hasattr(G, "_tool_roots"))

    # ---- grep-family PATTERN operands are text, recognised by the grammar ----
    ok, off, _ = reach(f"git --no-pager -C {ws}/granted grep -n -I -E --max-count=15 -e 'ft09\\.py.*bytes|{ws}[^ ]*ft09\\.py' -- {ws}/granted/sub")
    check("a git grep -e pattern is text, not a path (search-shaped line)", ok, off)
    ok, off, _ = reach(f"git --no-pager -C {ws}/granted grep -n -e 'x' -- {ws}/other")
    check("git grep's pathspec after -- is still judged", not ok and off == "other", off)
    ok, off, _ = reach(f"git -C {ws}/granted grep -C 3 '{ws}/other/x' -- {ws}/granted/sub")
    check("git grep's -C is context lines, and its positional pattern is text", ok, off)
    d, off = denied(f"git -C {ws}/other grep x")
    check("git's own -C before the subcommand is still a judged directory", d, off)
    ok, off, _ = reach(f"grep -rn '{ws}/other/never-opened' {ws}/granted/sub")
    check("grep's positional pattern is text", ok, off)
    ok, off, _ = reach(f"grep -rn needle {ws}/other")
    check("grep's file operand is still judged", not ok and off == "other", off)
    ok, off, _ = reach(f"grep -f {ws}/other/patterns {ws}/granted/sub")
    check("grep -f's operand IS a file and is judged", not ok and off == "other", off)
    ok, off, _ = reach(f"rg --regexp={ws}/other/x {ws}/granted")
    check("rg --regexp=... is text", ok, off)
    ok, off, _ = reach(f"grep -e{ws}/other/x {ws}/granted")
    check("an attached -e pattern is text", ok, off)
    ok, off, _ = reach(f"cat {ws}/other/x | grep -e '{ws}/other' ")
    check("per simple command: cat's operand is still judged", not ok and off == "other", off)
    d, off = denied(f"grep -e 'unbalanced {ws}/other/x")
    check("an unreadable line is judged as before, never less", d, off)

    # ---- #1366: an EXACT directory grant does not authorise a recursive search beneath it ----
    cache = os.path.expanduser("~/.cache")
    os.makedirs(cache, exist_ok=True)
    xbase = tempfile.mkdtemp(prefix="grep-exact-", dir=cache)
    xws = f"{xbase}/ws"
    os.makedirs(f"{xws}/granted/sub")
    os.makedirs(f"{xws}/other")
    open(f"{xws}/granted/f", "w").close()
    exact_dir = (f"path:{xws}/granted",)
    recursive_dir = (f"path:{xws}/granted/**",)

    def reach_exact(c, sc):
        return G.command_scope_reach(c, sc, xws, cwd=f"{xws}/granted")

    searches = (
        f"grep -r -n -I -E -s --max-count=20 -e needle -- {xws}/granted",
        f"rg needle {xws}/granted",
        f"git --no-pager -C {xws}/granted grep -n -I -E --max-count=20 -e needle -- {xws}/granted",
    )
    for c in searches:
        ok, off, resolved = reach_exact(c, exact_dir)
        check(f"an EXACT directory grant refuses recursive search: {c}",
              not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
              f"ok={ok} off={off} resolved={resolved}")
        ok, off, _ = reach_exact(c, recursive_dir)
        check(f"an explicitly recursive grant admits the same search: {c}", ok, off)
        carried = f"bash <<'EOF'\n{c}\nEOF"
        ok, off, resolved = reach_exact(carried, exact_dir)
        check(f"a shell heredoc cannot hide recursive search from an EXACT grant: {c}",
              not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
              f"ok={ok} off={off} resolved={resolved}")
        ok, off, _ = reach_exact(carried, recursive_dir)
        check(f"a recursive grant admits the same shell-heredoc search: {c}", ok, off)
    continued = "\\" + "\n"
    slashes = "\\"
    continuations = (
        f"grep -r needle {continued}{xws}/granted",
        f"grep -r needle {continued}   {xws}/granted",
        f"grep {continued} -r needle {xws}/granted",
        f"bash <<'EOF'\ngrep -r needle {continued}{xws}/granted\nEOF",
    )
    for c in continuations:
        ok, off, resolved = reach_exact(c, exact_dir)
        check(f"a backslash-newline continuation cannot hide recursive search: {c!r}",
              not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
              f"ok={ok} off={off} resolved={resolved}")
        ok, off, _ = reach_exact(c, recursive_dir)
        check(f"a recursive grant admits the continued search: {c!r}", ok, off)
    boundary_searches = (
        f"# note\n{searches[0]}",
        f"# don't\n{searches[0]}",
        f"true # note\n{searches[0]}",
        f"# note {continued}{searches[0]}",
        f"true # note {continued}{searches[0]}",
        f"grep -r -e '#needle' {continued}{xws}/granted",
        f"echo a {continued}#not-a-comment\n{searches[0]}",
        *(f"echo a {slashes * n}\n{searches[0]}" for n in (2, 4, 6)),
        f"bash <<'EOF'\necho a {slashes * 2}\n{searches[0]}\nEOF",
    )
    for c in boundary_searches:
        ok, off, resolved = reach_exact(c, exact_dir)
        check(f"comment and even-backslash boundaries preserve search refusal: {c!r}",
              not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
              f"ok={ok} off={off} resolved={resolved}")
        ok, off, _ = reach_exact(c, recursive_dir)
        check(f"a recursive grant admits the boundary search: {c!r}", ok, off)
    ansi_searches = (
        f"echo $'it\\'s'; {searches[0]}",
        f"echo $'it\\'s'; grep -r needle {continued}{xws}/granted",
        f"echo $'it\\'s'; \"grep\" -r needle {xws}/granted",
        f"echo $'it\\'s'; \\grep -r needle {xws}/granted",
        f"echo $'it\\'s'; 'grep' -r needle {xws}/granted",
        f"echo $'it\\'s'; g\\rep -r needle {xws}/granted",
        f"echo $'it\\'s'; gr''ep -r needle {xws}/granted",
        f"echo $'it\\'s'; gr\"\"ep -r needle {xws}/granted",
        f"echo $'it\\'s'; \"rg\" needle {xws}/granted",
        f"echo $'it\\'s'\n\"grep\" -r needle {xws}/granted",
        f"bash <<'EOF'\necho $'it\\'s'; \"grep\" -r needle {xws}/granted\nEOF",
        f"echo ${continued}'\\'' ;grep ${continued}'-r' needle {xws}/granted # '",
        f"echo ${continued}'\\'' ;grep ${continued}'-r' needle {xws}/granted \\'",
        f"echo ${continued}'\\'' ;grep -{continued}r needle {xws}/granted # '",
        f"echo ${continued}'\\'' ;g{continued}rep -r needle {xws}/granted # '",
        f"echo ${continued}'\\'' ;grep ${continued}'\\x2dr' needle {xws}/granted # '",
        f"x=${continued}'\\'' ;grep ${continued}'-r' needle {xws}/granted # '",
        f"echo $$'\\'' x' ; grep -r needle {xws}/granted #'",
        f"x=$$'\\'' y' ; grep -r needle {xws}/granted #'",
        f"echo $${continued}'\\'' x' ; grep -r needle {xws}/granted #'",
        f"echo ${continued}$'\\'' x' ; grep -r needle {xws}/granted #'",
        f"echo $$$$'\\'' x' ; grep -r needle {xws}/granted #'",
        f"echo $$'\\'' x' ; g{continued}rep -r needle {xws}/granted #'",
    )
    for c in ansi_searches:
        ok, off, resolved = reach_exact(c, exact_dir)
        check(f"ANSI-C quoting cannot hide a search from an EXACT grant: {c!r}",
              not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
              f"ok={ok} off={off} resolved={resolved}")
        ok, off, _ = reach_exact(c, recursive_dir)
        check(f"a recursive grant admits a search after ANSI-C text: {c!r}", ok, off)
    ansi_option_searches = (
        f"grep $'-r' needle {xws}/granted",
        f"grep ${continued}'-r' needle {xws}/granted",
        f"grep -${continued}'r' needle {xws}/granted",
        f"grep ${continued}'--recursive' needle {xws}/granted",
        f"grep -$'r' needle {xws}/granted",
        f"grep $'\\x2dr' needle {xws}/granted",
        f"grep $'\\055r' needle {xws}/granted",
        f"grep $'-R' needle {xws}/granted",
        f"grep $'--recursive' needle {xws}/granted",
        f"grep --$'recursive' needle {xws}/granted",
        f"grep $'-ir' needle {xws}/granted",
        f"grep $'\\u002dr' needle {xws}/granted",
        f"grep $'\\U0000002dr' needle {xws}/granted",
        f"grep $'\\055\\162' needle {xws}/granted",
        f"rg $'--max-depth=1' needle {xws}/granted",
    )
    for c in ansi_option_searches:
        ok, off, resolved = reach_exact(c, exact_dir)
        check(f"an ANSI-C-encoded recursive option cannot bypass an EXACT grant: {c!r}",
              not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
              f"ok={ok} off={off} resolved={resolved}")
        ok, off, _ = reach_exact(c, recursive_dir)
        check(f"a recursive grant admits the decoded option search: {c!r}", ok, off)
    for scope in (exact_dir, recursive_dir):
        ok, off, _ = reach_exact(f"rg $'--max-depth=0' needle {xws}/granted", scope)
        check("an ANSI-C-encoded depth-zero ripgrep option stays nonrecursive", ok, off)
    absolute_ansi = f"echo $'it\\'s'; /usr/local/bin/grep -r needle {xws}/granted"
    ok, off, resolved = reach_exact(absolute_ansi, exact_dir)
    check("an absolute quoted-search spelling cannot bypass the EXACT operand refusal",
          not ok and resolved and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
          f"ok={ok} off={off} resolved={resolved}")
    benign_ansi = (
        "git -C /nonexistent commit -m $'a\\nb'",
        "git -C /nonexistent log --format=$'%h\\t%s' -1",
        "printf $'x\\n'; git -C /nonexistent status",
        "gh pr comment 1 --body $'review\\nok'",
        "printf $'x\\n'; ls /nonexistent",
        "printf $'a\\tb'",
        "IFS=$'\\n' read -r x",
        "printf \"%s\" \"\\$'literal\"",
        "# $'comment text is not an ANSI-C opener\nprintf ok",
        f"echo ${continued}'\\'' ok # '",
        f"echo ${continued}${continued}'\\'' ;grep ${continued}'-r' needle {xws}/granted # '",
        f"echo $$'a\\'b' ; grep -r needle {xws}/granted",
    )
    for c in benign_ansi:
        for scope in (exact_dir, recursive_dir):
            ok, off, _ = reach_exact(c, scope)
            check(f"benign ANSI-C text and escaped dollar signs stay allowed: {c!r}", ok, off)
    for c in (f"$'grep' -r needle {xws}/granted",
              f"$'gr'ep -r needle {xws}/granted",
              f"grep -r needle $'{xws}/granted'"):
        for scope in (exact_dir, recursive_dir):
            ok, off, resolved = reach_exact(c, scope)
            check(f"an ANSI-C-decided program or path stays refused: {c!r}",
                  not ok and (scope is exact_dir or resolved == G.UNENUMERATED_TARGET),
                  f"ok={ok} off={off} resolved={resolved}")
    for c in ("printf $'unterminated",
              "printf $'\\U00110000'",
              "printf $'\\uD800'",
              "printf $'\\x01'",
              "printf $'\\cß'",
              f"printf $'\\cß'; grep -R needle {xws}/granted"):
        for scope in (exact_dir, recursive_dir):
            ok, off, resolved = reach_exact(c, scope)
            check(f"an unterminated or unrepresentable ANSI-C string stays unenumerated: {c!r}",
                  not ok and resolved == G.UNENUMERATED_TARGET,
                  f"ok={ok} off={off} resolved={resolved}")
    data_prose = f"cat > /tmp/exact-grant-prose <<'EOF'\n{searches[0]}\nEOF"
    ok, off, _ = reach_exact(data_prose, exact_dir)
    check("a recursive search written only as data-heredoc prose is not a reach", ok, off)
    ok, off, resolved = reach_exact(
        f"grep -r -e '{xws}/other/never-opened' -- {xws}/granted", exact_dir)
    check("the exact-directory refusal is the operand, never the pattern",
          not ok and os.path.realpath(resolved) == os.path.realpath(f"{xws}/granted"),
          f"ok={ok} off={off} resolved={resolved}")
    exact_file = (f"path:{xws}/granted/f",)
    for c in (f"grep -r -n -e needle -- {xws}/granted/f",
              f"grep -n needle {xws}/granted/f"):
        ok, off, _ = reach_exact(c, exact_file)
        check(f"an EXACT file grant still admits its search: {c}", ok, off)
    ok, off, _ = reach_exact(f"grep -r needle {xws}/granted", ("granted",))
    check("a named repo grant keeps its recursive meaning", ok, off)
    ok, off, _ = reach_exact(f"rg --max-depth=0 needle {xws}/granted", exact_dir)
    check("ripgrep depth zero does not read beneath the exact directory", ok, off)
    temp_root = tempfile.mkdtemp(prefix="grep-exact-temp-")
    ok, off, _ = G.command_scope_reach(f"grep -r needle {temp_root}", (f"path:{temp_root}",),
                                      xws, cwd=f"{xws}/granted")
    check("the independent temp-root allowance is unchanged", ok, off)
    home_root = f"{xbase}/member-home"
    os.makedirs(home_root)
    ok, off, _ = G.command_scope_reach(f"grep -r needle {home_root}", (f"path:{home_root}",),
                                      xws, cwd=f"{xws}/granted", home_markers=(home_root,))
    check("the independent member-home allowance is unchanged", ok, off)
    outside_dir = f"{xbase}/outside-grant"
    os.makedirs(outside_dir)
    ok, off, resolved = reach_exact(f"grep -r needle {outside_dir}", (f"path:{outside_dir}",))
    check("the issue's OUTSIDE-workspace exact directory is refused too",
          not ok and os.path.realpath(resolved) == os.path.realpath(outside_dir),
          f"ok={ok} off={off} resolved={resolved}")

    # ---- the same text as a pattern AND an operand: the operand is judged ----
    d, off = denied(f"grep '{ws}/other' {ws}/other")
    check("a path that is both the pattern and the operand is judged", d and off == "other", off)
    d, off = denied(f"grep -e '{ws}/other/x' -- {ws}/other/x")
    check("a pattern does not cover its own text named again as a file", d and off == "other", off)

    # ---- anything an expansion decides stays live (cbp-claude's must-deny rows) ----
    for c, why in ((f'grep -n x "$(cat /etc/shadow)"', "a substitution in a grep file operand"),
                   (f'grep x f; echo "$(cat /root/secret)"', "a substitution after a grep"),
                   ('grep -e foo "`cat /root/x`"', "backticks in a grep operand"),
                   ("grep x <<EOF\n$(cat /root/y)\nEOF", "a substitution in a heredoc to grep")):
        d, off = denied(c)
        check(f"must deny: {why}", d, off)
    d, off = denied(f'grep "$(cat {ws}/other/x)" {ws}/granted/f')
    check("must deny: a substitution INSIDE a pattern is lifted out and judged", d and off == "other", off)
    d, off = denied(f'P={ws}/other/x; grep "$P" {ws}/granted/f')
    check("must deny: a pattern from a variable is not a recorded literal", d and off == "other", off)
    d, off = denied(f"grep {ws}/other/* {ws}/granted/f")
    check("must deny: an UNQUOTED glob in the pattern position expands first", d and off == "other", off)

    # ---- only grep-family heads: other programs' arguments are judged as before ----
    d, off = denied(f"cat '{ws}/other/x'")
    check("a quoted operand of a non-pattern command is judged", d and off == "other", off)
    d, off = denied(f"python3 -c 'print(1)' {ws}/other/x")
    check("a non-grep program's operand is judged", d and off == "other", off)
    for c in (f"echo '{ws}/other/x'", f"git commit -m 'see {ws}/other/x'", f"tr '{ws}/other/x' y < {ws}/granted/f"):
        d, off = denied(c)
        check(f"a non-grep DATA operand is judged as before: {c.split()[0]}", d and off == "other", off)
    # sed and awk share grep's pattern-first grammar, but their PROGRAMS read and write files
    # (`sed 'w F'`, awk's `print > "F"`): only grep-family heads are exempt.
    for c in (f"sed 'w {ws}/other/x' {ws}/granted/f", f"sed -n '1r {ws}/other/x' {ws}/granted/f",
              f"awk '{{print > \"{ws}/other/x\"}}' {ws}/granted/f"):
        d, off = denied(c)
        check(f"must deny: a {c.split()[0]} program naming a file is judged", d and off == "other", off)
    # An unquoted expansion in the pattern position can split into an option (`X=-f` makes
    # `$X<ws>/...` a FILE operand). It is not recorded as a pattern, and pass 3 refuses it as
    # unenumerated too: two layers, so this row stays red if either holds.
    d, off = denied(f"grep $X{ws}/other/x {ws}/granted/f")
    check("must deny: an unquoted expansion in the pattern position", d, off)

    print("\nall checks pass" if not FAIL else f"\n{len(FAIL)} FAILED: {FAIL}")
    return 1 if FAIL else 0


if __name__ == "__main__":
    sys.exit(main())
