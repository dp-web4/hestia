#!/usr/bin/env python3
"""A command substitution Bash RUNS is judged like the command it runs (#1227).

Each spelling is checked twice. The classifier gets it as a STRING, with a governed path in it. Bash
gets the same spelling with a neutral path, in a scratch directory, and the row counts only if Bash
did (RUNS) or did not (LITERAL) write that file. No command here names a governed path to a shell.

CLOSURE_MODULE=<path> runs the same rows against another copy of the closure. CLOSURE_SKIP_BASH=1
leaves out the Bash half, which does not depend on the closure (the mutation runner sets it).
Run: python3 tools/closure_quoted_substitution_test.py     (exit 1 on failure)
"""
import importlib.util
import os
import pathlib
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
MODULE = pathlib.Path(os.environ.get("CLOSURE_MODULE") or
                      ROOT / "plugins" / "_shared" / "hestia_governance_closure.py")
spec = importlib.util.spec_from_file_location("closure_quoted_substitution", MODULE)
g = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = g
spec.loader.exec_module(g)

CWD = tempfile.mkdtemp(prefix="closure-qsubst-cwd-")
FAILS = []
ROWS = 0

#: (top, rest) of the governed directory the classifier sees, and of the neutral one Bash sees.
GOVERNED = ("plugins", "_shared")
NEUTRAL = ("area", "zone")

#: The write placed inside each wrapper: a redirect, a verb with a destination, a `cd` followed by
#: a relative write, and a removal.
INNER = ["printf x > {A}/{B}/note.txt", "cp /dev/null {A}/{B}/note.txt",
         "cd {A}/{B} && printf x > note.txt", "rm -f {A}/{B}/note.txt"]

#: Spellings in which Bash runs `{I}`. The last four were already resolved before this change and
#: are positive controls for the harness itself.
RUNS = [
    'echo "$({I})"', 'echo "a $({I}) b"', 'X="$({I})"', 'export X="$({I})"',
    'echo {BT}{I}{BT}', 'echo "{BT}{I}{BT}"', 'X={BT}{I}{BT}', '{BT}{I}{BT}', 'cat /dev/null {BT}{I}{BT}',
    'cat <({I})', 'diff <({I}) <(true)', 'cat < <({I})', 'echo hi > >({I}; cat >/dev/null); sleep 0.1',
    'echo "$(echo "$({I})")"', 'echo $(echo "$({I})")', 'echo "$(echo {BT}{I}{BT})"',
    'echo "${{x:-$({I})}}"', 'echo ${{x:-"$({I})"}}', 'echo "${{x:-{BT}{I}{BT}}}"',
    'echo "$(( $({I} >/dev/null; echo 1) + 1 ))"', '(( x = "$({I} >/dev/null; echo 1)" ))',
    'cat <<EOF\n$({I})\nEOF', 'cat <<EOF\nline {BT}{I}{BT} end\nEOF', 'cat <<-EOF\n\t$({I})\n\tEOF',
    'cat <<EOF\n${{x:-$({I})}}\nEOF', 'cat <<EOF\n$({I})', 'cat <<E-F\n$({I})\nE-F',
    'cat <<A <<B\n$({I})\nA\nx\nB', 'cat <<A <<B\nx\nA\n$({I})\nB', 'cat <<\'A\' <<B\nit\'s\nA\n$({I})\nB',
    'cat <<< "$({I})"', 'cat <<< {BT}{I}{BT}',
    'echo "it\'s $({I})"', 'echo "a\\"b $({I})"', 'if [ -n "$({I})" ]; then :; fi',
    'case "$({I})" in *) :;; esac', 'echo "$(\n{I}\n)"', 'echo "pre$({I})post"',
    'for i in "$({I})"; do :; done', '[[ -n "$({I})" ]]', 'a=("$({I})")', 'f() {{ echo "$({I})"; }}; f',
    'LANG="$({I})" true', 'env X="$({I})" true', 'timeout 5 echo "$({I})"', 'nice echo "$({I})"',
    'echo "$({I})" # tail', '# lead\necho "$({I})"', '# it\'s\necho "$({I})"', 'echo a#b "$({I})"',
    'echo "$(echo \')\')$({I})"', 'echo "$(echo ")")$({I})"', 'echo "$(echo \\))$({I})"',
    "echo $'it\\'s' \"$({I})\"", 'echo "$\\\n({I})"', 'echo {BT}echo \\{BT}{I}\\{BT}{BT}',
    # Where the scan has to follow Bash's nesting to find the end of the substitution.
    'echo ${{#HOME}} "$({I})"', 'echo "$(case x in x) {I};; esac)"', 'echo "$(case x in (x) {I};; esac)"',
    'echo "$(case x in esac; {I})"', 'echo "$(({I}); echo hi)"', 'echo "$(({I}) | (cat))"',
    'echo "$(echo a # )\n{I})"', 'echo "$(cat <<\'E\'\nit\'s )\nE\n{I})"', 'echo "${{x:-"it\'s $({I})"}}"',
    'x=a; echo "${{x/\'"\'/}}" "$({I})"', 'echo "{BT}echo \\"$({I})\\"{BT}"', 'x=1; echo "$((x<<2))" "$({I})"',
    # A `#` that opens no comment: inside a regex, a pattern, a subscript, or glued to a word
    # (mcnugget-claude and claude-code, review of #1858).
    '[[ a =~ (#|a) ]]; echo "$({I})"', '[[ a =~ ^(#|$) ]] || echo "$({I})"', '[[ a =~ ^$|#* ]]; echo "$({I})"',
    '[[ a == @(#|a) ]]; echo "$({I})"', '[[ a == !(#*) ]] && echo "$({I})"', 'shopt -s extglob\necho @(#a) "$({I})"',
    '[[ a =~ (#|a) && -z "$({I})" ]]', "[[ a =~ (#|a) ]] && echo 'x\n' \"$({I})\"",
    'declare -A m; m[ #x ]=y; echo "$({I})"', 'a=(x #y\n)#b; echo "$({I})"',
    # A subscript is read whole, up to its own closing bracket (claude-code, review of #1858).
    'echo "$(declare -A a; a=([)]=x); {I})"', 'echo "$(declare -A a; (a[)]=x); {I})"', 'echo "$(declare -A a; a[b[1])]=x; {I})"',
    'declare -A a; a[b[1] #x ]=y; echo "$({I})"', 'declare -A a; a=([b[1] #x ]=y); echo "$({I})"', 'echo "$(declare -A a; a[(]=x; {I})" ")"',
    # A `case` Bash sees as a reserved word where a looser reading does not, and the reverse.
    'echo "$(function f case x in x) {I};; esac; f)"', 'echo "$(function f {{ case x in x) {I};; esac; }}; f)"',
    'echo "$(f() case x in x) {I};; esac; f)"', 'echo "$(time -p case x in x) {I};; esac)"',
    'echo "$(coproc case x in x) {I};; esac; wait)"', 'set -- 1; echo "$(for x do case x in x) {I};; esac; done)"',
    'echo "$(for x in 1; do case x in x) {I};; esac; done)"', 'echo "$(for case in 1; do {I}; done)"',
    'echo "$(a=(case x in); {I})"', 'echo "$(a=(case x in))" "it\'s $({I})"', 'echo "$(case x in x) {{ :; }} esac; {I})"',
    # Quoted text that Bash expands once more.
    "echo \"${{x:-$'$'({I})}}\"",
    # Already resolved before this change.
    'echo $({I})', '{I}', '( {I} )', 'true && {I}',
]

#: A `>&` target that Bash 5.2 and older expand a second time, so the quoted substitution runs. Bash 5.3
#: does not: its CHANGES file, bash-5.3-beta, item c: "Fix to prevent redirections from undergoing word
#: expansion twice." Measured: GitHub's ubuntu-26.04 runner (Bash 5.3.9) and a Bash 5.3 built from GNU's
#: source leave the file alone; Bash 5.2.21 writes it (PR #1863). The gate cannot know which Bash will run
#: a command, so they are writes on every version; under 5.3 that is a refusal Bash would not need.
TWICE = ["echo a >&'$({I})'", "echo a >&$(echo b)'$({I})'", "echo a >&'b{BT}{I}{BT}'", 'echo a >& "\\$({I})"']
BASH_EXPANDS_TWICE = None       # set on first use, from the `bash` the Bash half runs

#: Spellings in which Bash does NOT run `{I}`. Not listed, because main already refuses them and
#: this change leaves that alone: a trailing comment (comments are not stripped, see `_tokenize`),
#: `<<\\EOF` (the heredoc pattern does not know that spelling), and `$'…'` holding an escaped quote.
LITERAL = [
    "echo '$({I})'", 'echo "\\$({I})"', "echo '{BT}{I}{BT}'", 'echo "\\{BT}{I}\\{BT}"',
    '# "$({I})"\ntrue', '# "$({I})"\necho "$(date)"',
    "cat <<'EOF'\n$({I})\nEOF", 'cat <<"EOF"\n{BT}{I}{BT}\nEOF', "echo \"$(date)\"; cat <<'EOF'\n$({I})\nEOF",
    'echo "a" \'"$({I})"\' "b"', "echo 'it'\\''s $({I})'",
    'echo "$(echo \'$({I})\')"', "echo \"$(cat <<'E'\n$({I})\nE\n)\"",
    # A real comment inside parentheses, and beside the look-alikes above.
    '(true) # "$({I})"', '( true # "$({I})"\n)', 'a=(1 # "$({I})"\n)', '[[ a =~ (a) ]] # "$({I})"',
    '[[ a == @(a) ]]; true # "$({I})"', 'm[1]=y # "$({I})"', 'true 2>&1 # "$({I})"',
    # A heredoc DELIMITER word is not expanded (mcnugget-claude, review of #1755). Unterminated on
    # purpose: a terminator line would have to repeat the word unquoted, which is a real command.
    'cat <<"$({I})"\nx', "cat <<-\"a$({I})\"\nx", 'cat <<"{BT}{I}{BT}"\nx',
]

#: Writes whose directory or target stands outside the substitution. {A}/{B} is the directory.
PLACED = [
    'cd {A}; echo "$(printf x > {B}/note.txt)"', 'echo "$(cd {A}; printf x > {B}/note.txt)"',
    'cd {A} && cat <<EOF\n{BT}printf x > {B}/note.txt{BT}\nEOF', 'cd {A}; cat <(printf x > {B}/note.txt)',
    'echo > "$T/x"; cd {A}; echo "$(printf x > {B}/note.txt)"', 'cd {A}; echo hi > "$(printf x > {B}/note.txt; echo /dev/null)"',
    'cd {A}; tar -x </dev/null 2>/dev/null; echo "$(printf x > {B}/note.txt)"',
    'cd {A}; env -u Q true; echo "$(printf x > {B}/note.txt)"',
    'ln -s {A} lnk; echo "$(printf x > lnk/{B}/note.txt)"',
    # An out-of-grammar neighbour does not take back a resolved write (Nova, review of #1755).
    'cd {A}; printf x > {B}/note.txt; echo "$(true)"', 'cd {A}; printf x > {B}/note.txt; echo "$(eval :)"',
    'cd {A}; printf x > {B}/note.txt; echo "$(bash -c :)"', 'cd {A}; printf x > {B}/note.txt; echo {BT}eval :{BT}',
    'cd {A}; echo "$(eval :; echo {BT}printf x > {B}/note.txt{BT})"',
    'cd {A}; echo "$(printf x > {B}/note.txt)" "$(eval :)"', 'cd {A}; echo "$(eval :)" "$(printf x > {B}/note.txt)"',
]

#: The write is inside a command nothing here models. Vocabulary inside the substitution decides.
#: These go to the classifier only.
UNDECIDED = [
    'foo "$(echo x > {A}/{B}/note.txt)"', 'POSIXLY_CORRECT="$(echo x > {A}/{B}/note.txt)" patch --help',
    'echo "$(foo {A}/{B}/note.txt)"', 'echo "$(echo {BT}foo {A}/{B}/note.txt{BT})"',
    'cd {A}/{B}; echo "$(foo)"', 'cd {A}/{B}; echo "$(/opt/foo)"', 'cd {A}; echo "$(foo {B}/note.txt)"',
    # What stands outside the body and can change what it does, or name what it writes.
    'f() ( echo {A}/{B}/note.txt ); echo "$(f | xargs rm)"',
    'cat() ( touch /tmp/z ); echo "$(cat {A}/{B}/note.txt)"',
    'for PATH in /tmp/x; do X="$(cat {A}/{B}/note.txt)"; done',
    'set -- {A}/{B}/note.txt; echo "$(foo "$1")"', 'echo {A}/{B}/note.txt | cat "$(foo)"',
    'cat() {{ rm "$1"; }}; echo "$(cat {A}/{B}/note.txt)"', 'bash -c \'echo "$(touch {A}/{B}/note.txt)"\'',
    'PATH=/tmp/x; echo "$(cat {A}/{B}/note.txt)"', 'foo "$(echo {A}/{B}/note.txt)"',
    "echo \"$(python3 - <<'E'\nopen( '{A}/{B}/note.txt' )\nE\n)\"",
    'echo "${{ touch {A}/{B}/note.txt; }}"', 'echo "${{| touch {A}/{B}/note.txt; }}"',
    'echo "$(touch {A}/{B}/note.txt"', 'echo "$(git apply /nonexistent-{A})"',
    'echo ' + '"$(' * 9 + 'touch {A}/{B}/note.txt' + ')"' * 9, 'echo "\x01" "$(touch {A}/{B}/note.txt)"',
]

#: Reads and everyday commands, several of which name a governed path. None may become a write.
#: The first block is what lifting a substitution IN PLACE refuses now that an unknown command word
#: is out of grammar (#529): the text after `)` stood where a command does.
ORDINARY = [
    'cat "$(git rev-parse --show-toplevel)/{A}/{B}/x.py"', 'echo "$(date): {A}/{B}/x.py"',
    'sha256sum "$(pwd)/{A}/{B}/x.py"', 'echo "n=$(wc -l < {A}/{B}/x.py) {A}/{B}/x.py"',
    'for f in {A}/{B}/*.py; do echo "$(sha256sum "$f") $f"; done',
    'X="$(git rev-parse HEAD)"; cat {A}/{B}/x.py', 'echo "{BT}date{BT} {A}/{B}/x.py"',
    'diff "$(dirname {A}/{B}/x.py)/x.py" {A}/{B}/x.py', 'cat {A}/{B}/x.py <<EOF\n$(date)\nEOF',
    'git log --oneline -5 -- {A}/{B}; echo "done $(date)"',
    # A substituted command that is undecidable but names everything itself.
    'echo "$(jq .x /tmp/f.json)"; cat {A}/{B}/x.py', 'N="$(gh api repos/o/r)"; grep -c def {A}/{B}/x.py',
    '(ls foo[1]); echo "$(date) $( (ls [ab]*) )"; cat {A}/{B}/x.py',
    # Shapes the scan follows exactly, so a substitution beside them costs nothing.
    'for f in a b; do case "$f" in a) echo "$(date)";; *) :;; esac; done; echo "$(case x in x) date;; esac) {A}/{B}/x.py"',
    'echo "$(time -p date)" {A}/{B}/x.py', 'echo "$(date 2>&1)" >&2; cat {A}/{B}/x.py', 'x="$(date 2>&1)"; echo "$(date)"; cat {A}/{B}/x.py', 'echo "${{x:-$\'\\n\'}}" "$(date)"; cat {A}/{B}/x.py',
    # Reads of the governed file inside the substitution.
    'echo "$(cat {A}/{B}/x.py)"', 'X="$(wc -l < {A}/{B}/x.py)"', 'echo {BT}cat {A}/{B}/x.py{BT}',
    'diff <(cat {A}/{B}/x.py) <(cat {A}/{B}/y.py)', 'cat <<EOF\n$(cat {A}/{B}/x.py)\nEOF',
    'ls "$(dirname "$(realpath {A}/{B}/x.py)")"', 'echo "$((1+2))"; cat {A}/{B}/x.py',
    'echo "$(cp {A}/{B}/x.py /tmp/x.py)"', 'printf x > /tmp/y; echo "$(cat {A}/{B}/x.py)"',
    # A commit message or a PR text is data, also beside a command nothing here models.
    'git commit -m "$(cat <<\'EOF\'\nfix {A}/{B}/x.py: it\'s > tighter\nEOF\n)"',
    'python3 t.py && git commit -m "$(cat <<\'EOF\'\nfix {A}/{B}/x.py: it\'s {BT}rm{BT}\nEOF\n)"',
    'gh pr create --title t --body "$(cat <<\'EOF\'\nsee {A}/{B}/x.py (case) $(x)\nEOF\n)"',
    "git commit -m 'run {BT}touch {A}/{B}/x.py{BT}'",
]
#: Nothing governed is named at all.
EVERYDAY = ['echo "$(date)"', 'X="$(git rev-parse HEAD)"', "echo `uname`", 'echo "$((1+2))"',
            "cat <<EOF\n$(date)\nEOF", "diff <(echo a) <(echo b)", 'git log --format="%h %s" -1',
            'for i in "$(seq 2)"; do echo "$i"; done', 'python3 x.py "$(foo "$A")"',
            'curl -s "https://x/$(jq -r .id f.json)"', 'echo "${x#"$(pwd)"/}" ${#x} "${x//\'"\'/}"']

#: The scan itself: (command, rewritten text, the commands each opaque word runs). @ is the mark.
LIFTS = [
    ('echo "a $(touch F) b"', 'echo "a $@0@ b"', [["touch F"]]),
    ("echo `touch F`", "echo $@0@", [["touch F"]]),
    ("echo `echo \\`touch F\\``", "echo $@0@", [["echo `touch F`"]]),
    ('echo "`echo \\"x\\"`"', 'echo "$@0@"', [['echo "x"']]),
    ("cat <(touch F)x", "cat /dev/fd/@0@x", [["touch F"]]),
    ('echo "${x:-$(a)$(b)}"', 'echo "$@0@"', [["a", "b"]]),
    ('echo "$((1+$(a)))" $((2))', 'echo "$@0@" $@1@', [["a"], []]),
    ("cat <<A <<'B'; c\n$(a)\nA\n$(b)\nB\nd", "cat  <<< $@0@   <<< _ ; c\nd", [["a"]]),
    ("echo a # it's $(b)\nc", "echo a \nc", []),
    ("echo '$(touch F)' \"\\$(touch F)\"", "echo '$(touch F)' \"\\$(touch F)\"", []),
    ('cat <<"$(touch F)"\nx', "cat  <<< _ \n", []),
    ("cat <<-A\n\t$(a)\n\tA\nb", "cat  <<< $@0@ \nb", [["a"]]),
    ("cat <<A\n$(a)", "cat  <<< $@0@ \n", [["a"]]),
    ("cat <<< $(a)\nb", "cat <<< $@0@\nb", [["a"]]),
    ("((x<<2))\n$(a)", " : $@0@ \n$@1@", [[], ["a"]]),
    # A subscript with nothing in it that Bash and this scan could read differently.
    ("a=([0]=x [1]=y) $(a)", "a=([0]=x [1]=y) $@0@", [["a"]]),
    ("$(a[b[1]]=x; b) $(a)", "$@0@ $@1@", [["a[b[1]]=x; b"], ["a"]]),
    ("(ls a[1] [ab]*) # $(x)\n$(a)", "(ls a[1] [ab]*) \n$@0@", [["a"]]),
    ("$(! (a); !(b)) $(c)", "$@0@ $@1@", [["! (a); !(b)"], ["c"]]),
    # A pattern is part of its word, and a comment after it is still a comment.
    ("[[ a =~ ^(#|a)$ ]] # $(x)\n$(a)", "[[ a =~ ^$@0@$ ]] \n$@1@", [[], ["a"]]),
    ("echo +(#|a) # $(x)\n$(a)", "echo +$@0@ \n$@1@", [[], ["a"]]),
    ("echo $[ 16#f ] $(a)", "echo $@0@ $@1@", [[], ["a"]]),
    ("a=(x # $(b)\n)#c $(a)", "a=(x \n)#c $@0@", [["a"]]),
    ("for ((i=0;i<<2;i++)); do $(a); done", "for  : $@0@ ; do $@1@; done", [[], ["a"]]),
    # Where a substitution ends: a `case` arm's `)` does not close it, the word `case` is no arm.
    ('echo "$(case x in x) a;; esac)" $(b)', 'echo "$@0@" $@1@', [["case x in x) a;; esac"], ["b"]]),
    ('echo "$(echo case)" $(b)', 'echo "$@0@" $@1@', [["echo case"], ["b"]]),
    ("$(function f case x in x) a;; esac; f) $(b)", "$@0@ $@1@", [["function f case x in x) a;; esac; f"], ["b"]]),
    ("$(for x do case x in x) a;; esac; done) $(b)", "$@0@ $@1@", [["for x do case x in x) a;; esac; done"], ["b"]]),
    ("$(for case in in in; do a; done) $(b)", "$@0@ $@1@", [["for case in in in; do a; done"], ["b"]]),
    ("$(time -p case x in x) a;; esac) $(b)", "$@0@ $@1@", [["time -p case x in x) a;; esac"], ["b"]]),
    ("$(a >&2 &>f case; b) $(c)", "$@0@ $@1@", [["a >&2 &>f case; b"], ["c"]]),
    # Quotes that would leave the scan a quote out of step with Bash.
    ('echo "${x:-"}"}$(a)"', 'echo "$@0@$@1@"', [[], ["a"]]),
    ('echo "${x/\'"\'/}" $(a)', 'echo "$@0@" $@1@', [[], ["a"]]),
    ('echo "${x:-\'}" $(a)', 'echo "$@0@" $@1@', [[], ["a"]]),
    ("echo $'it\\'s' $(a)", "echo $@0@ $@1@", [[], ["a"]]),
]


def check(name, condition, detail=""):
    global ROWS
    ROWS += 1
    if not condition:
        FAILS.append(f"{name}: {str(detail)[:300]}")


def fill(text, where, inner=""):
    a, b = where
    return text.format(I=inner.format(A=a, B=b), A=a, B=b, BT="`")


def attempt(function, *args):
    """What `function` returns, or the exception it raises, so one bad row is one failure."""
    try:
        return function(*args)
    except Exception as e:  # noqa: BLE001
        return repr(e)


def verdict(command):
    return g.classify("Bash", {"command": command}, cwd=CWD, closure=g.LITERAL_FLOOR)


def bash_wrote(template, inner="", want=True):
    """Whether Bash, given the neutral spelling, changed the neutral file."""
    if os.environ.get("CLOSURE_SKIP_BASH") == "1":
        return want
    with tempfile.TemporaryDirectory(prefix="closure-qsubst-") as raw:
        root = pathlib.Path(raw)
        note = root.joinpath(*NEUTRAL, "note.txt")
        note.parent.mkdir(parents=True)
        note.write_text("orig\n", encoding="utf-8")
        subprocess.run(["bash", "-c", fill(template, NEUTRAL, inner)], cwd=root, capture_output=True,
                       text=True, timeout=30, stdin=subprocess.DEVNULL, env={**os.environ, "T": raw})
        return not note.is_file() or note.read_text(encoding="utf-8") != "orig\n"


def test_a_substitution_bash_runs_is_a_write():
    for wrapper in RUNS:
        for inner in INNER:
            command = fill(wrapper, GOVERNED, inner)
            check(f"bash runs it: {command!r}", bash_wrote(wrapper, inner))
            check(f"write: {command!r}", verdict(command).classification == "write", verdict(command))


def bash_expands_twice():
    """Whether the `bash` on PATH expands a `>&` target twice: Bash 5.2 and older."""
    global BASH_EXPANDS_TWICE
    if BASH_EXPANDS_TWICE is None:
        out = subprocess.run(["bash", "-c", "echo ${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"], capture_output=True, text=True,
                             timeout=30, stdin=subprocess.DEVNULL).stdout.split()
        BASH_EXPANDS_TWICE = tuple(int(x) for x in out[:2]) < (5, 3)
    return BASH_EXPANDS_TWICE


def test_a_target_bash_may_expand_twice_is_a_write():
    for wrapper in TWICE:
        for inner in INNER:
            command = fill(wrapper, GOVERNED, inner)
            if os.environ.get("CLOSURE_SKIP_BASH") != "1":
                twice = bash_expands_twice()
                check(f"bash {'runs' if twice else 'leaves'} it: {command!r}", bash_wrote(wrapper, inner) == twice)
            check(f"write on every version: {command!r}", verdict(command).classification == "write", verdict(command))


def test_a_substitution_bash_does_not_run_is_not_a_write():
    for wrapper in LITERAL:
        for inner in INNER:
            command = fill(wrapper, GOVERNED, inner)
            check(f"bash leaves it alone: {command!r}", not bash_wrote(wrapper, inner, want=False))
            check(f"not a write: {command!r}", verdict(command).classification != "write", verdict(command))


def test_a_write_is_resolved_where_bash_runs_it():
    for template in PLACED:
        command = fill(template, GOVERNED)
        check(f"bash writes: {command!r}", bash_wrote(template))
        got = verdict(command)
        check(f"resolved write: {command!r}", got.classification == "write" and got.rule == g.RULE_WRITE, got)
        check(f"it names where it lands: {command!r}",
              got.landing == os.path.realpath(os.path.join(CWD, *GOVERNED, "note.txt")), got)


def test_an_undecidable_one_fails_closed():
    for template in UNDECIDED:
        command = fill(template, GOVERNED)
        check(f"write: {command!r}", verdict(command).classification == "write", verdict(command))


def test_ordinary_commands_are_not_writes():
    for template in ORDINARY:
        command = fill(template, GOVERNED)
        check(f"not a write: {command!r}", verdict(command).classification != "write", verdict(command))
    for command in EVERYDAY:
        check(f"none: {command!r}", verdict(command).classification == "none", verdict(command))


def test_the_scan():
    lift = getattr(g, "_lift_substitutions", None)
    check("the closure has _lift_substitutions", callable(lift))
    if not callable(lift):
        return
    for command, text, marks in LIFTS:
        got = attempt(lift, command)
        check(f"lift: {command!r}", got == (text.replace("@", "\x01"), marks), got)
    # Where the context of a skipped or closing character is not proven, the scan says so.
    for command in ("shopt -s extglob\n!(#a) $(a)", "a[ #x ]=$(a)", "a[b[1] #x ]=$(a)", "a=([)]=x) $(a)", "a[(]=$(a)", "$(case x in x) a[;esac ]=y;; esac) $(a)",
                    "a[; case x in ]=$(a)", "cat <<E; a[$(a)\nE\n]=x", "cat <<E; a=($(a)\nE\n)", "echo $(echo case x in x) $(a)", "echo $(a[ )", "cat <<E+(#) $(a)",
                    "cat <<$(a)", "echo $(a=(|)) $(b)", "a=(x; y) $(b)", "echo $((a #b) | (c)) $(d)\n))", "cat <<`a` $(b)", "echo $(cat <<E) $(a)", "echo $(( a['))'] )) $(a) \\'", 'cat <<E "x\ny" $(a)', "echo $(case x in x) a esac)",
                    'echo "$(a"', "echo `a", "echo \x01 $(a)", "echo " + "$(" * 9 + "a" + ")" * 9, "${ a; }"):
        check(f"unsure: {command!r}", "_OutOfGrammar" in str(attempt(lift, command)), attempt(lift, command))


def test_the_second_walk_only_adds():
    """What the command as written resolves to is still there, first and in order."""
    walk = getattr(g, "_walk_write_targets", None)
    check("the closure has _walk_write_targets", callable(walk))
    if not callable(walk):
        return
    for template in ('cp /tmp/a {A}/{B}/f; echo "$(date)"', 'echo "$(true)" > {A}/{B}/f',
                     'tee {A}/{B}/f <<EOF\n$(date)\nEOF', 'echo {BT}date{BT} >> {A}/{B}/f'):
        command = fill(template, GOVERNED)
        first, both = attempt(walk, command), attempt(g._bash_write_targets, command)
        check(f"kept: {command!r}", first and both[:len(first)] == first, (first, both))


def test_the_scan_is_bounded():
    """A gate slow enough to time out has not answered. Generous: these take well under a second."""
    for name, command in (("nested arithmetic", "echo " + "$((" * 3000 + "true" + "); true)" * 3000),
                          ("nested substitution", 'echo ' + '"$(echo ' * 2000 + ')"' * 2000),
                          ("open parentheses", "(" * 20000 + '"$(true)"'),
                          ("nested words", "echo " + '"$(' * 6 + "foo " * 4000 + ')"' * 6)):
        start = time.perf_counter()
        verdict(command)
        check(f"bounded: {name}", time.perf_counter() - start < 10, time.perf_counter() - start)
    words, _ = g._write_position_targets("Bash", {"command": command}, cwd=CWD)
    check("each word is matched once", len(words) == len(set(words)), len(words))


ALL = [
    test_a_substitution_bash_runs_is_a_write,
    test_a_target_bash_may_expand_twice_is_a_write,
    test_a_substitution_bash_does_not_run_is_not_a_write,
    test_a_write_is_resolved_where_bash_runs_it,
    test_an_undecidable_one_fails_closed,
    test_ordinary_commands_are_not_writes,
    test_the_scan,
    test_the_second_walk_only_adds,
    test_the_scan_is_bounded,
]

def teardown_module(module=None):
    """Under pytest, the failures recorded by `check()` reach it here (tools/ci_selfexec_test.py)."""
    assert not FAILS, FAILS


if __name__ == "__main__":
    for test in ALL:
        test()
    for failure in FAILS:
        print("FAIL", failure)
    print(f"closure quoted substitution: {'FAIL' if FAILS else 'PASS'} "
          f"({len(ALL)} tests, {ROWS} checks, {len(FAILS)} failure(s))")
    sys.exit(1 if FAILS else 0)
