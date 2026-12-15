"""Differential fuzz of the substitution scan: does it lose its place without raising?

argv: <patched closure source> <seed> <programs>
Each program is valid shell text that is awkward to scan, mutated at random, with one command
substitution in it that writes a file. The classifier gets it as a string with a governed path. If
it does not say `write`, Bash runs the same text with a neutral path in a scratch directory; if
Bash then wrote the file, the scan missed it: MISS (exit 1). Every command word here is a builtin
that changes nothing, or does not exist.
"""
import concurrent.futures
import importlib.util
import os
import pathlib
import random
import subprocess
import sys
import tempfile

spec = importlib.util.spec_from_file_location("closure_fuzz", sys.argv[1])
g = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = g
sys.dont_write_bytecode = True
spec.loader.exec_module(g)

W = "printf x > @A/@B/note.txt"
NOISE = [
    "[[ a =~ (#|a) ]]", "[[ a =~ ^$|#* ]]", "[[ a == @(#|a) ]]", "[[ a == !(#*) ]]", "[[ ( a == a ) ]]", "[[ a && ! b ]]",
    "[[ a =~ a|(b|c)# ]]", "shopt -s extglob\necho @(#a)", "shopt -s extglob\necho !(a) +(#)", "!(true)", "! (true)",
    "a=(x #y\n)", "a=( '#' \"x\" )", "a=(case x in)", "a+=(#x\n)", "a[1]=x", "a[ 1 + 1 ]=x", "declare -A m; m[ #x ]=y",
    "declare -A m; m[')']=y", "m=([1]=a [2]=b)", "a[1<<2]=x", "echo a[ #b",
    "case x in x) :;; esac", "case x in (x) :;; esac", "case x in a|x) : ;& b) :; esac", "case x in esac",
    "case x\nin\n# c )\nx) : #'\n;;\nesac", "case case in case) :;; esac", "case in in in) :;; esac", "case 'x' in x) { :; } esac",
    "echo case x in x", "echo case", "echo esac", ": case x in", "time -p case x in x) :;; esac", "time case x in x) :;; esac",
    "function f case x in x) :;; esac", "function f { case x in x) :;; esac; }", "f() case x in x) :;; esac", "f() { :; }", "f() ( : )",
    "coproc case x in x) :;; esac", "coproc c { case x in x) :;; esac; }", "for x do case x in x) :;; esac; done",
    "for x in 1; do case $x in 1) :;; esac; done", "for case in 1; do :; done", "for ((i=0;i<1;i++)); do :; done", "for ((;;)) { break; }",
    "select x do :; done", "while false; do :; done", "until true; do case x in x) :; esac done", "if true; then case x in x) :;; esac fi",
    "{ case x in x) :;; esac }", "! case x in x) :;; esac", "echo hi >&2", "echo >&2 case x in x", "true &> f", "true >| f", "true >&'f'", "echo \"${x:-$'a'}\"", "true >& \"f\"", ": 2>&1 #x'",
    "echo $((1<<2))", "echo $((16#ff))", "((x=1<<2))", "echo $[1<<2]", "echo $[ 16#ff ]", "((  x  )) #)", "echo $(( (1) + (2) ))",
    "echo $((true); :)", "echo $((true) | (cat))", "echo \"$(( 1 + 1 ))\"", "let x=1",
    "echo ${#x} ${x#y} ${x##*)} ${x%\\'}", "echo \"${x:-\"a b\"}\" ${x:-'}'}", "echo \"${x:-'}\"", "echo \"${x#'}'}\"", "echo \"${x/\\\"/}\"",
    "echo ${x:-`echo a`} ${x:-$(echo ')')}", "echo \"${x:-$(echo \"a)b\")}\"", "echo ${a[0]} ${a[@]} ${!x} $# $$ $! $?",
    "echo $'it\\'s' \"it's\" 'a\"b' \\' \\\"", "echo $\"hi\"", "echo a#b #c'", "# it's \"", "#", "echo \\#a '#' \"#\"",
    "echo `echo \\`echo a\\``", "echo `# c`", "echo \"`echo \\\"a\\\"`\"", "echo $(# c )\n)", "echo $(echo a # b\n)",
    "cat <<E\nit's (\nE", "cat <<'E' | cat\n$(x ' \nE", "cat <<-E\n\ta\n\tE", "cat <<\\E\n'\nE", "cat <<E <<'F'\n\"\nE\n'\nF", "cat <<<a", "cat <<<'#' #",
    "cat <<E\n`echo a`\nE", "cat <<E\n${x:-'}\nE", "cat <<\"E F\"\n'\nE F", "echo $(cat <<E\na)\nE\n)", "echo \"$(cat <<'E'\nit's\nE\n)\"",
    "cat <(echo a) > >(cat)", "diff <(:) <(:) #", "echo {a,#b} {a,b}", "echo a\\\n#b", "echo a \\\n#b\n", "echo ?(a|#b)",
    # Subscripts, nested and not, where they are assignments and where they are only words.
    "a[b[1]]=x", "declare -A a; a[b[1])]=x", "declare -A a; (a[)]=x)", "a=([)] y)", "a=([(] y)", "a=([ ) ]=y)", "a=(x[)] y)", "a=(x [1]+=y)",
    "declare -A a; a[b #x ]=y", "declare -A a; a[b[ #x ] ]=y", "declare -A a; a[\")\"]=y", "declare -A a; a['[']=y", "declare -A a; a[\\[]=y",
    "declare -A a; a[${x#[}]=y", "declare -A a; a[$(echo ])]=y", "declare -A a; a[`echo [`]=y", "declare -A a; a[;]=y", "declare -A a; a[|]+=y",
    "declare -A a; a[<]=y", "declare -A a; a[case x in x)]=y", "declare -A a; a[\n)\n]=y", "echo a[)", "echo [)]", "[ a = b ]", "(ls a[1])", "echo x[a",
    "unset 'a[)]'", "a[1]=(x)", "a[b]=[)]", "a=[)]", "declare a[)]=x", "declare -A a=([)]=x)", "x=1 a[)]=x", "a[1]=x b[)]=y", "a[1", "a]=x", "a[[]=x", "a[]]=x",
    "a[[]]=x", "case a[ in a[) :;; esac", "case x in a[)]) :;; esac", "echo ${a[)]}", "echo ${a[}]}", "echo \"${a[\\\"]}\"", "echo $(( a[1] ))", "echo $(( a[b[1]] ))",
    "((a[1]=2))", "echo $[ a[1] ]", "cat <<E; a[\nE\n]=x", "a=(<(echo a))", ": a;: b&: c", "echo [#a]", "echo [ #a",
]
HOLDS = ['echo "$(@W)"', "echo $(@W)", "echo `@W`", 'echo "`@W`"', 'x="$(@W)"', 'echo "${x:-$(@W)}"', "cat <(@W)", "cat <<E\n$(@W)\nE",
         'echo "$(@N; @W)"', 'echo "$(@N\n@W)"', 'echo "$(@N @J echo "$(@W)")"', "echo `@N; @W`", 'echo "$( (@N); @W)"', "case x in x) echo \"$(@W)\";; esac",
         'echo "$(case x in x) @N; @W;; esac)"', 'f() { @N; echo "$(@W)"; }; f', 'a=(@Q "$(@W)")', '[[ -n "$(@W)" ]]', 'echo "$((1+$(@W;echo 1)))"',
         '[[ @Q =~ (#|@Q) && -z "$(@W)" ]]', 'echo @Q "$(@W)" @Q']
JOIN = ["; ", "\n", " && ", " || ", " | ", " & ", " "]
WORDS = ["a", "'#'", "#b", '"it\'s"', "a#b", "\\'", "case", "in", "esac", "$'\\''", "\\)", "')'", "@(a)", "{a,b}", "${x}", "[)]", "a[)]", "a[1", "[", "]", "[#", "a[ #x ]"]
SPLICE = ["[)", ")]", "[(", "a[", "]=", "([", "a=([", "a[b[", "]] ", "#", " #", "'", '"', "(", ")", "|", " ", "\n", ";", "`", "\\", "\\\n", "$", "{", "}", "[", "]", "=", "!", "<<E", "\nE\n", " case x in ",
          " esac ", " in ", "x) ", ";;", "@(", "$(", "${x:-", "$((", "))", "[[ ", " ]]", " =~ ", "a=(", "$'", ">&", "time ", "do "]


def program(r):
    def fill(text, depth=0):
        while "@N" in text:
            text = text.replace("@N", r.choice(NOISE) if depth or r.random() < .7 else fill(r.choice(HOLDS).replace("@W", ":"), 1), 1)
        while "@Q" in text:
            text = text.replace("@Q", r.choice(WORDS), 1)
        return text.replace("@J", r.choice(JOIN))
    parts = [r.choice(NOISE) for _ in range(r.randrange(3))] + [fill(r.choice(HOLDS))] + [r.choice(NOISE) for _ in range(r.randrange(2))]
    text = parts[0]
    for p in parts[1:]:
        text += r.choice(JOIN) + p
    for _ in range(r.choice((0, 0, 1, 1, 2, 3))):
        at = r.randrange(len(text) + 1)
        text = text[:at] + r.choice(SPLICE) + text[at + r.choice((0, 0, 1)):]
    return text


def bash_wrote(text):
    with tempfile.TemporaryDirectory(prefix="closure-fuzz-", ignore_cleanup_errors=True) as raw:
        note = pathlib.Path(raw, "area", "zone", "note.txt")
        note.parent.mkdir(parents=True)
        try:
            subprocess.run(["bash", "-c", text.replace("@W", W).replace("@A", "area").replace("@B", "zone")], cwd=raw, timeout=5,
                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env={"PATH": os.environ["PATH"]})
        except subprocess.TimeoutExpired:
            pass
        return note.exists()


def main():
    r, total = random.Random(int(sys.argv[2])), int(sys.argv[3])
    programs = list(dict.fromkeys(p for p in (program(r) for _ in range(total)) if "@W" in p))
    unsure = []
    for p in programs:
        c = p.replace("@W", W).replace("@A", "plugins").replace("@B", "_shared")
        if g.classify("Bash", {"command": c}, cwd="/tmp", closure=g.LITERAL_FLOOR).classification != "write":
            unsure.append(p)
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        misses = [p for p, wrote in zip(unsure, pool.map(bash_wrote, unsure)) if wrote]
    for p in sorted(misses, key=len)[:40]:
        print("MISS", repr(p))
    print(f"seed {sys.argv[2]}: {len(programs)} programs, {len(unsure)} not called a write, {len(misses)} of those written by Bash")
    sys.exit(1 if misses else 0)


main()
