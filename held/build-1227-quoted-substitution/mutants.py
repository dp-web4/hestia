"""Does the held test notice each branch of the change being removed?

argv: <patched closure source, e.g. the builder's closure_rev.py> <scratch dir>
Each mutant edits one branch of the patched source, is written to the scratch dir, and the held test
is run against it. A mutant the test does not fail is printed as SURVIVED (exit 1).
"""
import os
import pathlib
import subprocess
import sys

TEST = pathlib.Path(__file__).resolve().parent / "closure_quoted_substitution_test.py.held"
#: (what is removed, the text in the patched source, what replaces it)
MUTANTS = [
    ("the lifted walk", "    if not _has_substitution(command):\n        return _walk", "    if True:\n        return _walk"),
    ("the line-continuation step of the opener test", 'command.replace("\\\\\\n", "")', "command"),
    ("targets of an out-of-grammar body", "undecided, found = True, oog.found", "undecided, found = True, []"),
    ("targets beside an undecided walk", "raise _OutOfGrammar(targets, words, whole)", "raise _OutOfGrammar((), words, whole)"),
    ("the resolved rule beside an undecided walk", "if isinstance(t, _ResolvedTarget):", "if False:"),
    ("the body's own vocabulary", "words.extend([at] + own + [_join_eff(at, w) for w in own])", "words.extend([at])"),
    ("the body's directory", "words.extend([at] + own", "words.extend(own"),
    ("vocabulary joined to the body's directory", " + [_join_eff(at, w) for w in own]", ""),
    ("a nested body's vocabulary", "                words.extend(oog.words)\n", ""),
    ("names from outside: expansions", " or bool(_OUTSIDE_NAME.search(body))", ""),
    ("names from outside: functions", "whole or fed or bool(names)", "whole or fed"),
    ("names from outside: shared stdin", "whole = whole or fed or", "whole = whole or"),
    ("the narrow haystack", "whole = whole or fed or bool(names) or bool(_OUTSIDE_NAME.search(body))", "whole = True"),
    ("the event directory of a body", "_bash_write_targets(body, cwd, at,", '_bash_write_targets(body, cwd, "",'),
    ("the PATH pin of a body", "at, path_pinned, names, links)", "at, True, names, links)"),
    ("the functions of a body", "path_pinned, names, links)", "path_pinned, None, links)"),
    ("the links of a body", "path_pinned, names, links)", "path_pinned, names, None)"),
    ("unsure fails closed", "raise _OutOfGrammar(targets, words + _rough_words(command))", "return targets"),
    ("going on after a redirect to a substitution", "                        if visit is None:\n                            raise", "                        if True:\n                            raise"),
    ("going on after an unmodelled find test", "            if visit is None:\n                raise\n            return False", "            raise"),
    ("a redirect operand's substitutions", "last = i + 1 if _is_punct(t) and t not in _SEPARATORS else i", "last = i"),
    ("hidden words in the vocabulary", "    hidden = _substitution_words(command)\n", "    hidden = []\n"),
    ("hidden words of a -c string", "                    out.extend(_substitution_words(s))\n", ""),
    ("heredoc text is data in the vocabulary", "_tokenize(_strip_heredoc_bodies(body)) if not _is_punct(t))\n            except", "_tokenize(body) if not _is_punct(t))\n            except"),
    ("backticks", '        if s[i] == "`":\n            return self.backtick(i + 1, quoted)\n', ""),
    ("backtick escapes", "if s[i] == \"\\\\\" and s[i + 1:i + 2] in escapes:", "if False:"),
    ("the double-quoted backtick escape", "if quoted == '\"' else (\"`\", \"\\\\\", \"$\")", "if False else (\"`\", \"\\\\\", \"$\")"),
    ("arithmetic", "                if end is not None:\n                    return self.mark(since), end\n            end =", "            end ="),
    ("a command that opens with a subshell", "                    break\n                i += 1\n        except", "                    return i + 1\n                i += 1\n        except"),
    ("parameter expansions", '        if s.startswith("{", j):\n            return self.parameter(j + 1, quoted)\n', ""),
    ("quotes nested in a parameter expansion", "            elif c == '\"':\n                i = self.quoted(i + 1)[1]\n            elif c == \"'\" and not plain", "            elif c == \"'\" and not plain"),
    ("quotes in a parameter pattern", "plain = quoted and op not in tuple(\"#%/^,@\")", "plain = quoted"),
    ("the in-shell substitution", '        if s[i:i + 1] in tuple(" \\t\\n|"):\n            raise _OutOfGrammar()', "        if False:\n            raise _OutOfGrammar()"),
    ("$'…'", "        if s.startswith(\"'\", j) and not quoted:\n            return self.mark(len(self.marks)), self.ansi_c(j + 1)\n", ""),
    ("process substitutions", 'if got is None and c in "<>" and s.startswith("(", self.peek(i + 1)):', "if False:"),
    ("the /dev/fd spelling", '[self.s[j:end]], "/dev/fd/")', "[self.s[j:end]])"),
    ("comments", 'if c == "#" and not word:', "if False:"),
    ("comments only at a word start", 'if c == "#" and not word:', 'if c == "#":'),
    ("single quotes", "            if c == \"'\":\n                k = self.past(i + 1, \"'\")\n                out", "            if False:\n                k = self.past(i + 1, \"'\")\n                out"),
    ("case arms", "elif c == \")\" and not (cases and cases[-1] == depth):", 'elif c == ")":'),
    ("esac", 'elif head and word == "esac" and cases and cases[-1] == depth:', "elif False:"),
    ("case only as a command word", 'elif head and word == "case":', 'elif word == "case":'),
    ("expanding heredoc bodies", "        body.quoted(0, None)\n", ""),
    ("quoted heredoc delimiters", "        if literal:\n            return \" <<< _ \", k + 1\n", ""),
    ("several heredocs on a line", "                for at, strip, name, literal in pending:", "                for at, strip, name, literal in pending[:1]:"),
    ("tab-stripped terminators", '(line.lstrip("\\t") if strip else line) == word', "line == word"),
    ("unterminated heredocs", "            i = k = self.n          # Bash warns", "            return \" <<< _ \", self.n\n            i = k = self.n          # Bash warns"),
    ("here-strings", '                if s.startswith("<", i):\n                    out.append("<<<")\n                    i += 1\n                    continue\n', ""),
    ("arithmetic commands", 'if c == "(" and head and s.startswith("(", self.peek(i + 1)):', "if False:"),
    ("line continuations in an opener", '        while self.s.startswith("\\\\\\n", i):\n            i += 2\n        return i', "        return i"),
    ("the mark byte in a command", '    if "\\x01" in command:\n        raise _OutOfGrammar()\n', ""),
    ("the depth bound", "if self.depth >= _MAX_SUBST_DEPTH:", "if False:"),
    ("the re-scan bound", "if self.rescanned > 4 * self.n + 4096:", "if False:"),
    ("one match per word", "words = dict.fromkeys((_vocab_tokens(cmd) if oog.whole else []) + oog.words)", "words = (_vocab_tokens(cmd) if oog.whole else []) + oog.words"),
]


def main():
    source = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
    scratch = pathlib.Path(sys.argv[2])
    scratch.mkdir(parents=True, exist_ok=True)
    survived = 0
    for k, (name, old, new) in enumerate(MUTANTS):
        if source.count(old) != 1:
            raise SystemExit(f"mutant {name!r}: anchor count {source.count(old)} != 1")
        path = scratch / f"mutant_{k:02}.py"
        path.write_text(source.replace(old, new), encoding="utf-8")
        compile(path.read_text(encoding="utf-8"), str(path), "exec")
        try:
            run = subprocess.run([sys.executable, "-B", str(TEST)], capture_output=True, text=True, timeout=600,
                                 env={**os.environ, "CLOSURE_MODULE": str(path), "CLOSURE_SKIP_BASH": "1"})
            failed, last = run.returncode != 0, (run.stdout.splitlines() or [run.stderr[-200:]])[-1]
        except subprocess.TimeoutExpired:
            failed, last = True, "timed out"
        survived += not failed
        print(f"{'killed  ' if failed else 'SURVIVED'} {name}: {last}", flush=True)
    print(f"{len(MUTANTS) - survived} of {len(MUTANTS)} mutants killed")
    sys.exit(1 if survived else 0)


main()
