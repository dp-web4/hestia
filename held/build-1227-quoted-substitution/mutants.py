"""Does the held test notice each branch of the change being removed?

argv: <patched closure source, e.g. the builder's closure_rev.py> <scratch dir> [text in the names to run]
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
    ("parameter expansions", '        if s.startswith("{", j):\n            return self.parameter(j + 1, quoted)\n', ""),
    ("quotes nested in a parameter expansion", "            elif c == '\"':\n                i = self.quoted(i + 1)[1]\n            elif c == \"'\" and not plain", "            elif c == \"'\" and not plain"),
    ("quotes in a parameter pattern", "plain = quoted and op not in tuple(\"#%/^,@\")", "plain = quoted"),
    ("the in-shell substitution", '        if s[i:i + 1] in tuple(" \\t\\n|"):\n            raise _OutOfGrammar()', "        if False:\n            raise _OutOfGrammar()"),
    ("$'…'", "        if s.startswith(\"'\", j) and not quoted:\n            return self.mark(len(self.marks)), self.ansi_c(j + 1)\n", ""),
    ("the /dev/fd spelling", '[self.s[j:end]], "/dev/fd/")', "[self.s[j:end]])"),
    ("a command that opens with a subshell", "end = j + 1 if s.startswith(\")\", j) else None", "end = j + 1 if s.startswith(\")\", j) else i + 1"),
    ("a quote inside arithmetic", "            if \"'\" in s[start:end]:\n                raise _OutOfGrammar()", "            if False:\n                raise _OutOfGrammar()"),
    ("several heredocs on a line", "                for at, strip, name, literal in pending:", "                for at, strip, name, literal in pending[:1]:"),
    ("process substitutions", "            elif c in \"<>\" and s.startswith(\"(\", self.peek(i + 1)):\n                got = self.process(i)\n            elif grouped", "            elif grouped"),
    ("single quotes", "                i = self.past(i + 1, \"'\")\n                got = s[start:i], i", "                got = \"'\", i + 1"),
    ("comments", "            if c == \"#\" and not word:", "            if False:"),
    ("comments only at a word start", "            if c == \"#\" and not word:", "            if c == \"#\":"),
    ("proof before a comment is skipped", "            if c == \"#\" and not word:\n                proven(skipping=True)", "            if c == \"#\" and not word:"),
    ("doubt about a negated group", "                    doubt.append(depth)", "                    pass"),
    ("doubt about a subscript", "                    brackets += 1", "                    brackets += 0"),
    ("brackets inside a subscript", "if c == \"[\" and (brackets or re", "if c == \"[\" and (re"),
    ("proof at every parenthesis", "            if c in \"()\":\n                proven()", "            if False:\n                proven()"),
    ("proof before a case opens", "                        proven()\n                        if not case[1]", "                        if not case[1]"),
    ("proof before an esac", "                    proven()\n                    if not was", "                    if not was"),
    ("proof before a heredoc body", "                if pending:\n                    proven(skipping=True)", "                if pending:\n                    pass"),
    ("a heredoc body inside an array", "                    if arrays:\n                        raise _OutOfGrammar()\n                for", "                for"),
    ("a negated group balances", "(skipping and doubt and doubt", "(doubt and doubt"),
    ("regex groups", "grouped = c == \"(\" and (regex or (", "grouped = c == \"(\" and (False or ("),
    ("the bar of a regex", "\" \\t\\n;&<>\" if regex else", "\" \\t\\n;|&()<>\" if regex else"),
    ("extended globs", "(word[-1:] in tuple(\"?*+@!\") and (word != \"!\" or not head))", "False"),
    ("$[ … ]", "        if s.startswith(\"[\", j):\n            return self.group(j + 1, \"[\", \"]\")\n", ""),
    ("arrays hold no reserved word", "                    arrays.append(depth)", "                    pass"),
    ("two readings of where $(( ends", "            if s.startswith(\"(\", k) and self.group(j + 1)[1] != end + 1:", "            if False:"),
    ("an operator inside an array", "            if arrays and c in \";|&<>(\":", "            if False:"),
    ("text glued to an array", "word, i, head = \"\\0\", i + 1, False", "word, i, head = \"\", i + 1, False"),
    ("case arms", "            elif c == \")\" and not (cases and cases[-1] == depth):", "            elif c == \")\":"),
    ("a case is confirmed by its `in`", "                    case = [False, was]", "                    case, _ = None, cases.append(depth)"),
    ("a `case` this scan did not recognise", "                        if not case[1] or doubt:\n                            raise _OutOfGrammar()", "                        if not case[1]:\n                            continue"),
    ("a misplaced esac", "                    if not was or cases[-1] != depth:\n                        raise _OutOfGrammar()\n", ""),
    ("esac", "                elif word == \"esac\" and cases:", "                elif False:"),
    ("the name after function", "                    want, head = None, True\n                elif want == \"name\"", "                    want, head = None, False\n                elif want == \"name\""),
    ("the name after for", "                elif want == \"name\":\n                    want = \"do\"\n", "                elif False:\n                    want = \"do\"\n"),
    ("the do after a bare for name", "want, head = None, word == \"do\"", "want, head = None, False"),
    ("time -p", " or last == \"time\" and word in (\"-p\", \"--\")", ""),
    ("an operand expanded twice", "                if operand and (s.startswith", "                if False and (s.startswith"),
    ("an ANSI-C quote decoded in a parameter", "            elif plain and c == \"$\" and s.startswith(\"'\", self.peek(i + 1)):", "            elif False:"),
    ("the ampersand of a redirect", "op + s[i] in (\">>\", \">&\", ", "op + s[i] in (\">>\", "),
    ("a newline inside a word before a heredoc body", "                if pending and \"\\n\" in s[start:got[1]]:", "                if False:"),
    ("expansions in a heredoc delimiter", "            elif c == \"`\" or s.startswith((\"$(\", \"${\"), i):\n                raise _OutOfGrammar()\n", ""),
    ("a heredoc delimiter cut by a parenthesis", " or s.startswith(\"(\", i):\n            raise _OutOfGrammar()\n        return word", ":\n            raise _OutOfGrammar()\n        return word"),
    ("arithmetic commands", "and (head or want == \"name\"):", "and False:"),
    ("arithmetic for", "and (head or want == \"name\"):", "and head:"),
    ("a heredoc pending at the close", "                    if pending:\n                        raise _OutOfGrammar()\n                    return", "                    return"),
    ("expanding heredoc bodies", "        body.quoted(0, None)\n", ""),
    ("quoted heredoc delimiters", "        if literal:\n            return \" <<< _ \", k + 1\n", ""),
    ("tab-stripped terminators", '(line.lstrip("\\t") if strip else line) == word', "line == word"),
    ("unterminated heredocs", "            i = k = self.n          # Bash warns", "            return \" <<< _ \", self.n\n            i = k = self.n          # Bash warns"),
    ("here-strings", '                if s.startswith("<", i):\n                    out.append("<<<")\n                    i += 1\n                    continue\n', ""),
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
    for k, (name, old, new) in enumerate([("nothing (the test must pass)", "", "")] + MUTANTS):
        if old and len(sys.argv) > 3 and sys.argv[3] not in name:
            continue
        if old and source.count(old) != 1:
            raise SystemExit(f"mutant {name!r}: anchor count {source.count(old)} != 1")
        path = scratch / f"mutant_{k:02}.py"
        path.write_text(source.replace(old, new) if old else source, encoding="utf-8")
        compile(path.read_text(encoding="utf-8"), str(path), "exec")
        try:
            run = subprocess.run([sys.executable, "-B", str(TEST)], capture_output=True, text=True, timeout=120,
                                 env={**os.environ, "CLOSURE_MODULE": str(path), "CLOSURE_SKIP_BASH": "1"})
            failed, last = run.returncode != 0, (run.stdout.splitlines() or [run.stderr[-200:]])[-1]
        except subprocess.TimeoutExpired:
            failed, last = True, "timed out"
        if not old:
            if failed:
                raise SystemExit(f"the unmutated source fails: {last}")
            continue
        survived += not failed
        print(f"{'killed  ' if failed else 'SURVIVED'} {name}: {last}", flush=True)
    ran = sum(len(sys.argv) < 4 or sys.argv[3] in m[0] for m in MUTANTS)
    print(f"{ran - survived} of {ran} mutants killed")
    sys.exit(1 if survived else 0)


main()
