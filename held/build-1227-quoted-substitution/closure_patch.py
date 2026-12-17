"""#1227: the closure-source edits, as anchored replacements (shared by the tests and the builder)."""


def once(text, old, new):
    if text.count(old) != 1:
        raise SystemExit(f"anchor count {text.count(old)} != 1: {old[:70]!r}")
    return text.replace(old, new)


LIFT = r'''# ── Command substitutions (#1227) ────────────────────────────────────────────────────────────
#
# Bash runs the command inside `"$( … )"`, a backtick pair, `<( … )` / `>( … )` and an expanding
# heredoc body exactly as it runs an unquoted `$( … )`. Only that last spelling is visible to the
# tokenizer, where `(` and `)` are separators; in the others the inner command stays glued in one
# word, or is stripped with the heredoc, and its write is never resolved.
#
# THIS IS A SECOND QUOTE WALK, AND `_tokenize` SAYS THERE MUST BE ONLY ONE. The rule it protects is
# that two models must never DECIDE one command between them. They do not: the command as written
# is tokenized and walked by shlex alone, exactly as before, and what this walk finds is only ADDED
# to that (`_bash_write_targets`). Where this walk is wrong it can add a refusal or miss what was
# missed already; it cannot remove anything. Where it is unsure it raises: out of grammar.
_SUBST_OPEN = re.compile(r"`|\$\(|[<>]\(|\$\{[\s|]|\$\{[^{}]*\$'[^']*(?:\$|\\[0-7xuUc])")
#: What an ANSI-C quote can hold that matters once it is decoded inside `"${ … }"`.
_ANSI_C_LIVE = re.compile(r"""[$`}"]|\\[0-7xuUc"]""")
_SUBST_MARK = re.compile("\x01([0-9]+)\x01")
_PARAM_NAME = re.compile(r"[!#]?(?:[A-Za-z_][A-Za-z0-9_]*|[0-9]+|[@*#?$!-])?(?:\[[^\]]*\])?")
#: One word as the text spells it, after any blanks.
_WORD = re.compile(r"""[ \t]*(?:'[^']*'|"(?:[^"\\]|\\.)*"|\\.|[^\s;|&<>()'"\\])*""", re.S)
#: Reserved words after which Bash still looks for a reserved word (so `case` is the keyword).
_BEFORE_COMMAND = _CONTROL_FLOW_BODY | _CONTROL_FLOW_COND | {"{", "}", "!", "time", "coproc", "fi", "done"}
#: Deeper nesting than this is unsure. It bounds the work: each level is scanned again as a
#: command of its own, and a gate that is slow enough to time out has not answered.
_MAX_SUBST_DEPTH = 6


def _has_substitution(command: str) -> bool:
    return bool(_SUBST_OPEN.search(command.replace("\\\n", "")))


def _rough_words(text: str) -> list:
    """Vocabulary of text nothing here could parse: split at every quote, bracket and operator."""
    return [w for w in re.split(r"[\s\"'`(){}\[\];|&<>$=,]+", text) if w]


class _SubstitutionLift:
    """One scan of a command in Bash's own nesting. `code` rewrites it with every expansion that
    can hold a command replaced by one opaque word, and `marks[k]` lists the command texts that
    word number k runs. The opaque word keeps a `$`, so it is still a substitution to
    `_has_subst`; a process substitution is the `/dev/fd/N` path Bash makes of it."""

    def __init__(self, text, depth=0):
        self.s, self.n, self.marks = text, len(text), []
        self.depth, self.rescanned = depth, 0

    def mark(self, since, bodies=(), prefix="$"):
        """Fold what was recorded from mark `since` on, plus `bodies`, into one opaque word."""
        self.marks[since:] = [[b for m in self.marks[since:] for b in m] + list(bodies)]
        return f"{prefix}\x01{since}\x01"

    def peek(self, i):
        """The next index Bash reads: a backslash-newline vanishes before tokens are formed."""
        while self.s.startswith("\\\n", i):
            i += 2
        return i

    def past(self, i, char):
        k = self.s.find(char, i)
        if k < 0:
            raise _OutOfGrammar()
        return k + 1

    def command_end(self, i):
        """The index of the `)` that closes a command opened just before `i`."""
        if self.depth >= _MAX_SUBST_DEPTH:
            raise _OutOfGrammar()
        since = len(self.marks)
        self.depth += 1
        end = self.code(i, nested=True)[1]
        self.depth -= 1
        del self.marks[since:]
        return end

    def expansion(self, i, quoted):
        """(opaque word, index past it) for the expansion that opens at `i`, or None. `quoted`:
        what it stands in, `"` (double quotes), "body" (an expanding heredoc) or "" (neither)."""
        s = self.s
        if s[i] == "`":
            return self.backtick(i + 1, quoted)
        j = self.peek(i + 1)
        if s.startswith("(", j):
            k, since = self.peek(j + 1), len(self.marks)
            if s.startswith("(", k):
                end = self.arithmetic(k + 1)
                if end is not None:
                    return self.mark(since), end
            end = self.command_end(j + 1)
            if s.startswith("(", k) and self.group(j + 1)[1] != end + 1:
                raise _OutOfGrammar()       # after `$((` Bash finds the end by parentheses alone
            del self.marks[since:]
            return self.mark(since, [s[j + 1:end]]), end + 1
        if s.startswith("{", j):
            return self.parameter(j + 1, quoted)
        if s.startswith("[", j):
            return self.group(j + 1, "[", "]")
        if s.startswith("'", j) and not quoted:
            return self.mark(len(self.marks)), self.ansi_c(j + 1)
        return None

    def group(self, i, opener="(", closer=")"):
        """(opaque word, index past its closer) of text Bash reads as part of one word up to the
        matching closer: an extended glob, a regex group, `$[ … ]`. It holds no comment, reserved
        word or heredoc, only quotes and expansions."""
        s, depth, since = self.s, 0, len(self.marks)
        while i < self.n:
            c = s[i]
            if c == "\\":
                i += 2
                continue
            if c == "'":
                i = self.past(i + 1, "'")
                continue
            if c == '"':
                i = self.quoted(i + 1)[1]
                continue
            got = self.expansion(i, "") if c in "$`" else None
            if got is None and c in "<>" and s.startswith("(", self.peek(i + 1)):
                got = self.process(i)
            if got:
                i = got[1]
                continue
            if c == opener:
                depth += 1
            elif c == closer and not depth:
                return self.mark(since), i + 1
            elif c == closer:
                depth -= 1
            i += 1
        raise _OutOfGrammar()

    def backtick(self, i, quoted):
        s, body = self.s, []
        escapes = ("`", "\\", "$", '"') if quoted == '"' else ("`", "\\", "$")
        while i < self.n and s[i] != "`":
            if s[i] == "\\" and s[i + 1:i + 2] in escapes:
                i += 1
            body.append(s[i])
            i += 1
        if i >= self.n:
            raise _OutOfGrammar()
        return self.mark(len(self.marks), ["".join(body)]), i + 1

    def arithmetic(self, i):
        """`$(( … ))` from past its second `(`: the index past `))`, or None when the parentheses
        say this is a command that starts with a subshell, `$(( … ); … )`."""
        s, depth, since, start, level = self.s, 0, len(self.marks), i, self.depth
        end = None
        try:
            while i < self.n:
                c = s[i]
                if c == "\\":
                    i += 2
                    continue
                if c == '"':
                    i = self.quoted(i + 1)[1]
                    continue
                got = self.expansion(i, '"') if c in "$`" else None
                if got:
                    i = got[1]
                    continue
                if c == "(":
                    depth += 1
                elif c == ")" and depth:
                    depth -= 1
                elif c == ")":
                    j = self.peek(i + 1)
                    end = j + 1 if s.startswith(")", j) else None
                    break
                i += 1
        except _OutOfGrammar:
            self.depth = level
        if end is not None:
            if "'" in s[start:end]:
                raise _OutOfGrammar()   # a quote here may hold the parentheses that were counted
            return end
        del self.marks[since:]
        # The caller reads the same text again as a command, so bound what that can add up to.
        self.rescanned += i - start
        if self.rescanned > 4 * self.n + 4096:
            raise _OutOfGrammar()
        return None

    def ansi_c(self, i):
        while i < self.n and self.s[i] != "'":
            i += 2 if self.s[i] == "\\" else 1
        if i >= self.n:
            raise _OutOfGrammar()
        return i + 1

    def parameter(self, i, quoted):
        """`${ … }` from past its `{`."""
        s, since = self.s, len(self.marks)
        if s[i:i + 1] in tuple(" \t\n|"):
            raise _OutOfGrammar()       # `${ cmd; }` (Bash 5.3, ksh) runs cmd in this shell
        op = s[_PARAM_NAME.match(s, i).end():][:1]
        # Inside double quotes `'` is literal in `${x:-…}`, and quotes in `${x#…}`, `${x/…}`.
        plain = quoted and op not in tuple("#%/^,@")
        while i < self.n and s[i] != "}":
            c = s[i]
            if c == "\\":
                i += 2
            elif c == '"':
                i = self.quoted(i + 1)[1]
            elif c == "'" and not plain:
                i = self.past(i + 1, "'")
            elif c in "<>" and not quoted and s.startswith("(", self.peek(i + 1)):
                i = self.process(i)[1]
            elif plain and c == "$" and s.startswith("'", self.peek(i + 1)):
                j = self.ansi_c(self.peek(i + 1) + 1)
                if _ANSI_C_LIVE.search(s[i + 1:j]):
                    raise _OutOfGrammar()   # Bash decodes the quote here, then expands the result
                i = j
            else:
                got = self.expansion(i, quoted if plain else "") if c in "$`" else None
                i = got[1] if got else i + 1
        if i >= self.n:
            raise _OutOfGrammar()
        return self.mark(since), i + 1

    def process(self, i):
        """`<( … )` or `>( … )` from its first character."""
        j = self.peek(i + 1) + 1
        end = self.command_end(j)
        return self.mark(len(self.marks), [self.s[j:end]], "/dev/fd/"), end + 1

    def quoted(self, i, closer='"'):
        """(text, index past the closer) of double-quoted text. `closer` None: the whole of an
        expanding heredoc body."""
        s, out = self.s, []
        while i < self.n and s[i] != closer:
            c = s[i]
            if c == "\\":
                out.append("" if s.startswith("\\\n", i) else s[i:i + 2])
                i += 2
                continue
            got = self.expansion(i, closer or "body") if c in "$`" else None
            if got:
                out.append(got[0])
                i = got[1]
                continue
            out.append(c)
            i += 1
        if closer and i >= self.n:
            raise _OutOfGrammar()
        return "".join(out), i + 1

    def delimiter(self, i):
        """(word, is quoted, index past it) of a heredoc delimiter, which Bash never expands."""
        s, word, literal = self.s, "", False
        i = self.peek(i)
        while s[i:i + 1] in (" ", "\t"):
            i = self.peek(i + 1)
        while i < self.n and s[i] not in " \t\n;|&()<>":
            c = s[i]
            if s.startswith("\\\n", i):
                i += 2
            elif c == "\\":
                word, literal, i = word + s[i + 1:i + 2], True, i + 2
            elif c == "$" and s[i + 1:i + 2] in ("'", '"'):
                i += 1
            elif c in "'\"":
                k = self.past(i + 1, c)
                if "\\" in s[i:k]:
                    raise _OutOfGrammar()
                word, literal, i = word + s[i + 1:k - 1], True, k
            elif c == "`" or s.startswith(("$(", "${"), i):
                raise _OutOfGrammar()
            else:
                word, i = word + c, i + 1
        if not word and not literal or s.startswith("(", i):
            raise _OutOfGrammar()
        return word, literal, i

    def heredoc(self, i, strip, word, literal, nested):
        """(redirect that stands for the heredoc, index past its terminator line)."""
        s, start = self.s, i
        while i < self.n:
            k = self.n if s.find("\n", i) < 0 else s.find("\n", i)
            line = s[i:k]
            while not literal and k < self.n and (len(line) - len(line.rstrip("\\"))) % 2:
                j, k = k + 1, self.n if s.find("\n", k + 1) < 0 else s.find("\n", k + 1)
                line = line[:-1] + s[j:k]       # Bash joins these before it looks for the word
            if (line.lstrip("\t") if strip else line) == word:
                break
            i = k + 1
        else:
            if nested:
                raise _OutOfGrammar()
            i = k = self.n          # Bash warns and takes the rest of the input as the body
        if literal:
            return " <<< _ ", k + 1
        body = _SubstitutionLift(s[start:i], self.depth)
        body.quoted(0, None)
        return " <<< " + self.mark(len(self.marks), [b for m in body.marks for b in m]) + " ", k + 1

    def code(self, i, nested=False):
        """(rewritten text, index) of command text: up to the end, or when `nested` up to the `)`
        that closes it. Comments and heredoc bodies are dropped from the rewritten text.

        Two kinds of decision here can hide text: skipping some, and opening or closing a level.
        `proven` is asked before every one of them, and raises where the context does not prove it
        (mcnugget-claude and claude-code, review of #1858). A `#`, a parenthesis or a `case` inside
        a pattern, a regex or a subscript is only a character; a `)` after a `case` pattern closes
        nothing, so every `case WORD in` must be one this scan saw as a reserved word, and so must
        its `esac`."""
        s, out, depth, pending = self.s, [], 0, []
        cases, arrays = [], []      # the depth of each open `case`, and of each `NAME=( … )`
        doubt = []                  # the depth of each `!( … )`: a pattern or a negated subshell
        word, last = "", ""         # the word being read, and the one before it
        head = True                 # Bash would recognise a reserved word here
        case = None                 # after `case`: [its WORD was read, it was a reserved word]
        want = None                 # after `for`, `select`, `function`: what comes next
        cond = regex = False
        brackets = 0                # open `[` of what may be a subscript, which Bash reads whole

        def proven(skipping=False):
            # A `!( … )` balances its parentheses in both readings, so only a skip is in doubt.
            if brackets or regex or (skipping and doubt and doubt[-1] <= depth):
                raise _OutOfGrammar()

        while True:
            c, start = s[i:i + 1], i
            grouped = c == "(" and (regex or (word[-1:] in tuple("?*+@!") and (word != "!" or not head)))
            if word and not grouped and (not c or c in (" \t\n;&<>" if regex else " \t\n;|&()<>")):
                was, head = head, False
                if arrays:
                    pass
                elif want == "function":
                    want, head = None, True
                elif want == "name":
                    want = "do"
                elif case and case[0]:
                    if word == "in":
                        proven()
                        if not case[1] or doubt:
                            raise _OutOfGrammar()
                        cases.append(depth)
                        head = True         # `esac` may follow at once
                    case = None
                elif case:
                    case[0] = True
                elif word == "case":
                    case = [False, was]
                elif word == "esac" and cases:
                    proven()
                    if not was or cases[-1] != depth:
                        raise _OutOfGrammar()
                    cases.pop()
                    head = True
                elif want == "do":
                    want, head = None, word == "do"
                elif cond:
                    cond = word != "]]"
                    head = not cond
                elif was and word in ("for", "select", "function"):
                    want = "function" if word == "function" else "name"
                elif was and word == "[[":
                    cond = True
                else:
                    head = was and (word in _BEFORE_COMMAND or last == "time" and word in ("-p", "--"))
                regex = word == "=~"
                word, last = "", word
            if not c:
                break
            if c == "\\":
                if not s.startswith("\\\n", i):
                    out.append(s[i:i + 2])
                    word += "\0"
                i += 2
                continue
            if c == "#" and not word:
                proven(skipping=True)
                i = self.n if s.find("\n", i) < 0 else s.find("\n", i)
                continue
            got = None
            if c == "'":
                i = self.past(i + 1, "'")
                got = s[start:i], i
            elif c == '"':
                text, i = self.quoted(i + 1)
                got = '"' + text + '"', i
            elif c in "$`":
                got = self.expansion(i, "")
            elif c in "<>" and s.startswith("(", self.peek(i + 1)):
                got = self.process(i)
            elif grouped:
                got = self.group(i + 1)
            if got:
                if pending and "\n" in s[start:got[1]]:
                    raise _OutOfGrammar()       # whose heredoc body starts at that newline?
                out.append(got[0])
                word, i = word + "\0", got[1]
                continue
            if arrays and c in ";|&<>(":
                raise _OutOfGrammar()       # no operator belongs in `NAME=( … )`
            if c == "<" and s.startswith("<", self.peek(i + 1)):
                head = False
                i = self.peek(self.peek(i + 1) + 1)
                if s.startswith("<", i):
                    out.append("<<<")
                    i += 1
                    continue
                proven(skipping=True)
                strip = s.startswith("-", i)
                name, literal, i = self.delimiter(i + strip)
                pending.append((len(out), strip, name, literal))
                out.append(" <<< _ ")
                continue
            if c in "<>":
                # The whole operator: the `&` and `|` in `>&` and `>|` start no command.
                i = self.peek(i + 1)
                op = c
                while s[i:i + 1] in tuple("<>&|") and op + s[i] in (">>", ">&", ">|", "<&", "<>"):
                    op, i = op + s[i], self.peek(i + 1)
                out.append(op)
                head = False
                operand = _WORD.match(s, i) if op == ">&" else None
                if operand and (s.startswith("(", operand.end()) or _SUBST_OPEN.search(operand.group())
                                and re.search(r"[\"'\\]", operand.group())):
                    raise _OutOfGrammar()       # Bash expands this operand twice, quotes or not
                continue
            if c == "\n":
                out.append(c)
                i, head = i + 1, not (arrays or cond or want == "name")
                if pending:
                    proven(skipping=True)
                    if arrays:
                        raise _OutOfGrammar()
                for at, strip, name, literal in pending:
                    out[at], i = self.heredoc(i, strip, name, literal, nested)
                pending = []
                continue
            if c in "()":
                proven()
            if c == "(" and s.startswith("(", self.peek(i + 1)) and (head or want == "name"):
                since, end = len(self.marks), self.arithmetic(self.peek(i + 1) + 1)
                if end is not None:
                    out.append(" : " + self.mark(since) + " ")
                    i, head, want = end, True, "do" if want else None
                    continue
            if c == "(":
                depth += 1
                if last[-1:] == "=" and s[i - 1] == "=":
                    arrays.append(depth)
                elif last == "!" and s[i - 1] == "!":
                    doubt.append(depth)
            elif c == ")" and not (cases and cases[-1] == depth):
                if cond and nested and not depth or cases and cases[-1] > depth:
                    raise _OutOfGrammar()
                if nested and not depth:
                    if pending:
                        raise _OutOfGrammar()
                    return "".join(out), i
                if doubt and doubt[-1] == depth:
                    doubt.pop()
                if arrays and arrays[-1] == depth:
                    arrays.pop()
                    depth -= 1
                    out.append(c)
                    word, i, head = "\0", i + 1, False     # `NAME=( … )` is still one word
                    continue
                depth -= 1 if depth else 0
            if c in ";|&()" and not regex:
                head = not (arrays or cond)
                case = None
            elif c not in " \t" or regex and c == "|":
                if c == "[" and (brackets or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", word) or arrays and not word):
                    brackets += 1
                elif c == "]" and brackets:
                    brackets -= 1
                word += c
            out.append(c)
            i += 1
        if nested:
            raise _OutOfGrammar()
        return "".join(out), i


def _lift_substitutions(command: str) -> tuple:
    """(rewritten command, marks). See `_SubstitutionLift`. Raises when unsure."""
    if "\x01" in command:
        raise _OutOfGrammar()
    lift = _SubstitutionLift(command)
    return lift.code(0)[0], lift.marks


def _substitution_words(command: str) -> list:
    """Words of every command that `command` runs in a substitution, at any depth, for the
    out-of-grammar vocabulary scan. The text of a heredoc inside one is data, not vocabulary: a
    commit message that names a gate file is not a mention of it."""
    if not _has_substitution(command):
        return []
    out = []
    try:
        for body in [b for bodies in _lift_substitutions(command)[1] for b in bodies]:
            try:
                out.extend(t for t in _tokenize(_strip_heredoc_bodies(body)) if not _is_punct(t))
            except ValueError:
                out.extend(_rough_words(body))
            out.extend(_substitution_words(body))
    except Exception:  # noqa: BLE001 - unsure: every word counts
        out.extend(_rough_words(command))
    return out


'''

UNION = '''def _bash_write_targets(command: str, cwd=None, eff="", path_pinned=True, functions=None,
                        future_ln=None) -> list:
    """All write-position arguments across a compound command: redirect targets plus each
    simple command's write positions, each resolved against the cd-tracked effective cwd.
    Raises on tokenizer failure (caller -> unparseable posture) and raises _OutOfGrammar on
    any out-of-grammar construct (caller -> out-of-grammar posture).

    The command is walked as written. When it holds a command substitution it is walked again
    with each one lifted out (#1227), and every substituted command is judged by this same
    function, in the directory, and after the functions and links, that stand where Bash runs it
    (`eff`, `functions`, `future_ln`). The results are UNIONED, and a walk that ends out of
    grammar does not take back a target another walk resolved: _OutOfGrammar carries it
    (Nova, #1755)."""
    path_pinned = path_pinned and not _PATH_WORD.search(command)
    start = (cwd, eff, path_pinned, functions, future_ln)
    if not _has_substitution(command):
        return _walk_write_targets(command, *start)
    targets, words, undecided, whole = [], [], False, False
    try:
        targets = _walk_write_targets(command, *start)
    except _OpaqueWriter:
        raise
    except _OutOfGrammar:
        undecided = whole = True
    except Exception:  # noqa: BLE001 - unparseable as written: every raw token is a candidate
        undecided = whole = True
        words.extend(command.split())
    try:
        lifted, marks = _lift_substitutions(command)
    except Exception:  # noqa: BLE001 - unsure where a substitution ends
        raise _OutOfGrammar(targets, words + _rough_words(command))
    fed = "|" in lifted or "<" in lifted       # a substitution shares the stdin of its command
    waiting = set(range(len(marks)))

    def visit(mark, at, names, links):
        nonlocal undecided, whole
        waiting.discard(mark)
        for body in marks[mark]:
            try:
                found = _bash_write_targets(body, cwd, at, path_pinned, names, links)
            except _OpaqueWriter:
                raise
            except _OutOfGrammar as oog:
                undecided, found = True, oog.found
                words.extend(oog.words)
                if oog.whole:
                    own = _vocab_tokens(body)
                    words.extend([at] + own + [_join_eff(at, w) for w in own])
                    # What an undecidable body can write is named by its own words and its
                    # directory, unless something outside it can supply a name.
                    whole = whole or fed or bool(names) or bool(_OUTSIDE_NAME.search(body))
            except Exception:  # noqa: BLE001 - this body does not parse
                undecided, whole, found = True, True, []
                words.extend(_rough_words(body))
            targets.extend(t for t in found if t not in targets)

    try:
        found = _walk_write_targets(lifted, *start, visit=visit)
        targets.extend(t for t in found if t not in targets)
    except _OpaqueWriter:
        raise
    except Exception:  # noqa: BLE001 - only the rewritten text failed
        undecided = whole = True
    for mark in sorted(waiting):
        undecided = whole = True               # never reached, so its directory is not known
        visit(mark, eff, functions, future_ln)
    if undecided:
        raise _OutOfGrammar(targets, words, whole)
    return targets


#: An expansion, glob or escape in a substituted command: its words are not all its own.
_OUTSIDE_NAME = re.compile(r"[$`*?\\[{~\\\\]")


def _walk_write_targets(command: str, cwd=None, eff="", path_pinned=True, functions=None,
                        future_ln=None, visit=None) -> list:
    """One walk of one command text. `visit(mark, eff, functions, links)` is called for each
    substitution of a lifted text, where Bash would run it; see `_bash_write_targets`."""
    if visit is None:
        if _has_ansi_c_quote(command):
            raise _OutOfGrammar()
        command = _strip_heredoc_bodies(command)
    toks = _tokenize(command)
'''


def patch_closure(src):
    # 1. The out-of-grammar signal can carry what was resolved before, and beside, it.
    src = once(src, '''    cannot be resolved. The caller (_write_position_targets) turns it into the
    RULE_OUT_OF_GRAMMAR posture — a write iff closure vocabulary appears anywhere."""
''', '''    cannot be resolved. The caller (_write_position_targets) turns it into the
    RULE_OUT_OF_GRAMMAR posture — a write iff closure vocabulary appears anywhere.

    `found`: write targets that WERE resolved, and stay writes. `words`: vocabulary of the
    substituted commands, which the scan of the raw text cannot see. `whole` False: only a
    substituted command that names everything itself is undecided, so `words` is the haystack and
    the rest of the line, which did resolve, is not (#1227)."""
    def __init__(self, found=(), words=(), whole=True):
        super().__init__()
        self.found, self.words, self.whole = list(found), list(words), whole


class _ResolvedTarget(str):
    """A resolved write target handed up beside an out-of-grammar vocabulary list."""
''')
    # 2. The vocabulary scan sees the words of substituted commands.
    src = once(src, '''    try:
        toks = _tokenize(command)
    except Exception:
        return command.split()
    out = [t for t in toks if not _is_punct(t)]
''', '''    hidden = _substitution_words(command)
    try:
        toks = _tokenize(command)
    except Exception:
        return command.split() + hidden
    out = [t for t in toks if not _is_punct(t)] + hidden
''')
    src = once(src, '''                    try:
                        out.extend(_tokenize(s))
                    except Exception:
                        out.append(s)
''', '''                    try:
                        out.extend(_tokenize(s))
                    except Exception:
                        out.append(s)
                    out.extend(_substitution_words(s))
''')
    # 3. The union, and the walk under a new name.
    src = once(src, '''def _bash_write_targets(command: str, cwd=None) -> list:
    """All write-position arguments across a compound command: redirect targets plus each
    simple command's write positions, each resolved against the cd-tracked effective cwd.
    Raises on tokenizer failure (caller -> unparseable posture) and raises _OutOfGrammar on
    any out-of-grammar construct (caller -> out-of-grammar posture)."""
    if _has_ansi_c_quote(command):
        raise _OutOfGrammar()
    toks = _tokenize(_strip_heredoc_bodies(command))
''', LIFT + UNION)
    src = once(src, '''    future_ln = []
    stdin_src = None  # `< file` source for the current simple command (patch input)
    eff = ""  # relative cwd accumulator; _flush_simple_command composes it with the event cwd
    # A bare name run by find -exec / xargs is found through PATH; trust it only when no word of
    # this line (heredoc bodies included, to err toward refusing) names PATH (Nova, #1356).
    path_pinned = not _PATH_WORD.search(command)
    defined_functions = {}
''', '''    future_ln = list(future_ln or [])
    stdin_src = None  # `< file` source for the current simple command (patch input)
    # `eff` is the relative cwd accumulator; _flush_simple_command composes it with the event cwd.
    # A bare name run by find -exec / xargs is found through PATH; trust it only when no word of
    # the line (heredoc bodies included, to err toward refusing) names PATH (Nova, #1356): the
    # caller's `path_pinned`.
    defined_functions = dict(functions or {})
    visited = 0  # tokens whose substitutions have been judged

    def find_exec_open(words):
        try:
            return _find_exec_open(words)
        except _OutOfGrammar:
            if visit is None:
                raise
            return False  # the flush below says it again, and the walk goes on
''')
    src = once(src, '''        t = toks[i]
        if t == ";" and _find_exec_open(cur):
''', '''        t = toks[i]
        # Bash expands a word where it stands, before the command runs: `eff` is right here. A
        # redirect's operand is judged with its operator, which consumes it.
        last = i + 1 if _is_punct(t) and t not in _SEPARATORS else i
        while visit is not None and visited <= last and visited < len(toks):
            for mark in _SUBST_MARK.findall(toks[visited]):
                visit(int(mark), eff, dict(defined_functions), list(future_ln))
            visited += 1
        if t == ";" and find_exec_open(cur):
''')
    src = once(src, '''                    if _has_subst(nxt):
                        raise _OutOfGrammar()  # substitution in a redirect (write) position
''', '''                    if _has_subst(nxt):
                        if visit is None:
                            raise _OutOfGrammar()  # substitution in a redirect (write) position
                        deferred_oog = True  # the same, once later substitutions are judged
                        i += 2
                        continue
''')
    # 4. The verdict: resolved targets are judged as resolved targets, the vocabulary as before.
    src = once(src, '''        except _OutOfGrammar:
            # Undecidable write set: hand the FULL vocabulary token list up, so classify()
            # can fail closed iff closure vocabulary appears anywhere in the command.
            return _vocab_tokens(cmd), "out-of-grammar"
''', '''        except _OutOfGrammar as oog:
            # Undecidable write set: hand the FULL vocabulary token list up, so classify()
            # can fail closed iff closure vocabulary appears anywhere in the command. What was
            # resolved goes first and stays a resolved write. Each word is matched once (a
            # match costs a realpath, and nested commands repeat their words).
            words = dict.fromkeys((_vocab_tokens(cmd) if oog.whole else []) + oog.words)
            return [_ResolvedTarget(t) for t in oog.found] + list(words), "out-of-grammar"
''')
    src = once(src, '''        for t in targets:
            marker = closure.match(t, cwd=cwd, position=position)
            if marker:
''', '''        for t in targets:
            if isinstance(t, _ResolvedTarget):
                t, position, rule = str(t), "write", RULE_WRITE
            elif note == "out-of-grammar":
                position, rule = "read", RULE_OUT_OF_GRAMMAR
            marker = closure.match(t, cwd=cwd, position=position)
            if marker:
''')
    return src
